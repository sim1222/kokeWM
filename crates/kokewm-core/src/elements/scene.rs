// SPDX-License-Identifier: GPL-3.0-or-later
//! The scene of one output as data (its windows, layer-shell surfaces, the input method's
//! popups, overlays, cursor and drag icon), and the Smithay render elements made from it.

use std::any::Any;
use std::rc::Rc;
use std::sync::Once;

use koke_color::{AdaptStage, OutputAdapt, ScanoutEligibility, SurfaceDecode};
use koke_geom::{
    Affine2, GeomError, GlobalLogical, Homography, OutputFrame, OutputPhysical, Point, Rect,
    Scale120, Size,
};
use koke_render::ops::TextureColor;
use smithay::backend::allocator::{Buffer as _, Fourcc};
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::element::surface::{
    KindEvaluation, WaylandSurfaceRenderElement, WaylandSurfaceTexture,
    render_elements_from_surface_tree,
};
use smithay::backend::renderer::element::{
    AsRenderElements, Element, Id, Kind, RenderElement, UnderlyingStorage, render_elements,
};
use smithay::backend::renderer::utils::{
    Buffer, CommitCounter, DamageSet, OpaqueRegions, RendererSurfaceStateUserData,
};
use smithay::backend::renderer::{Color32F, ImportAll, Renderer, RendererSuper, Texture};
use smithay::desktop::{LayerSurface, PopupManager, Window};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::user_data::UserDataMap;
use smithay::utils::{
    Buffer as BufferCoords, Logical, Physical, Point as SmithayPoint, Rectangle, Scale,
    Size as SmithaySize, Transform,
};
use smithay::wayland::alpha_modifier::AlphaModifierSurfaceCachedState;
use smithay::wayland::compositor::{
    SurfaceData, TraversalAction, with_states, with_surface_tree_downward,
};
use smithay::wayland::dmabuf::get_dmabuf;

use super::backdrop::BackdropElement;
use super::color::{
    ColorRenderer, ColorSurfaceElement, LayerElement, RootColor, SceneColor, SurfaceColors,
    adapt_key, adapted_id,
};
use super::commit::{DrawnBits, commit_of};
use super::cursor::CursorElement;
use super::effect::{
    BackdropEffect, EffectRenderer, PlaneEffect, RoundedArea, SdfShape, ShapePlace, SnapshotKey,
    ThumbnailKey,
};
use super::effect::{MeshEffect, MeshPart, MeshShape, Radii, UserBinding, UserShade};
use super::ghost::{GhostElement, GhostGlass};
use super::image::ImageElement;
use super::layer::{ClientClip, layer_geometry};
use super::plane::{
    MeshElement, PlaneElement, Sampled, ShapeElement, cropped_src, rounded_coverage, surely_opaque,
};
use super::scanout::ScanoutShapeElement;
use super::ui::aero::GlassMap;
use super::ui::{UiElement, UiPiece, UiUnder, ui_elements};
use crate::fx::{ShaderSecond, Squeeze, VisualState};
use crate::geom_bridge::{
    global_point_from_smithay, point_to_smithay, rect_from_smithay, rect_to_smithay,
    render_scale_to_smithay,
};
use crate::input::OutputId;
use crate::output::planes::{CursorFacts, FrameFacts, SourceBuffer, SourceFacts};
use crate::wm::WindowId;

/// What one output draws: the windows among the layer-shell surfaces and, above them, the
/// input method's popups, the session lock, the overlays, the icon of a drag and the cursor.
/// Data only: no renderer resources.
#[derive(Debug, Default)]
pub(crate) struct SceneSnapshot {
    /// Front to back.
    pub(crate) windows: Vec<SceneWindow>,
    /// The ghosts of closed windows, front to back: in front of the windows behind the
    /// fullscreen ones ([`SceneLayer::Windows`]).
    pub(crate) ghosts: Vec<SceneGhost>,
    /// The ghosts of overlay panels that unmapped (m4-plan E4), front to back: in front of the
    /// overlay panels ([`SceneLayer::Overlay`]).
    pub(crate) overlay_ghosts: Vec<SceneGhost>,
    /// How many of the front `windows` are fullscreen on this output, in front of every
    /// other window there: they are drawn above the top layer ([`SceneLayer::Fullscreen`]),
    /// the others below it.
    pub(crate) fullscreen: usize,
    /// The layer-shell surfaces, front to back within each of their layers.
    pub(crate) layers: Vec<SceneLayerSurface>,
    /// While the session is locked: what hides everything behind it.
    pub(crate) lock: Option<SceneLock>,
    /// Above the windows, front to back (the debug scene of M1b).
    pub(crate) overlays: Vec<SceneOverlay>,
    /// Above everything.
    pub(crate) cursor: Option<SceneCursor>,
    /// While anything captures: the capture indicator's badge, in front of the cursor and
    /// everything else, on the output's scanout alone (m6-plan 4.6).
    pub(crate) indicator: Option<SceneIndicator>,
    /// Trusted controls on this output's scanout, front to back, under the capture badge.
    pub(crate) scanout_panels: Vec<ScanoutShapeElement>,
    /// While a pick is open (m6-plan 4.6): its cover's shapes, front to back, under the
    /// capture indicator's badge and in front of everything else, on the output's scanout
    /// alone (no capture shows them: CP-M6-4's J-4586).
    pub(crate) scanout_shapes: Vec<SceneScanoutShape>,
    /// A cursor of the policy's that shows on this output (m6-plan 4.8): in the cursor tile,
    /// instead of [`Self::cursor`] or under it.
    pub(crate) cursor_decoration: Option<SceneCursorDecoration>,
    /// The icon of a client's drag: right under the cursor.
    pub(crate) drag_icon: Option<SceneSurface>,
    /// The input method's candidate popups on this output, above every panel and window
    /// ([`SceneLayer::ImePopup`]).
    pub(crate) ime_popups: Vec<SceneSurface>,
    /// Where the window the user moves would go if dropped now, while that snaps it to this
    /// output ([`SceneLayer::SnapPreview`]).
    pub(crate) snap_preview: Option<SceneSnapPreview>,
    /// The captures of the output that its frame carries (ADR-010 decision 2); not drawn.
    pub(crate) captures: Vec<crate::output::capture::CaptureEncode>,
    /// Names the output's effect elements ([`EffectNamespace`]).
    pub(crate) effects: EffectNamespace,
    /// While kokeWM starts: the black it fades in from ([`SceneLayer::Fade`]).
    pub(crate) fade: Option<SceneFade>,
    /// While an overview mode shows on the output: what it draws ([`SceneLayer::Overview`]).
    pub(crate) overview: Option<SceneOverview>,
    /// The lines annotate drew on the output ([`SceneLayer::Annotations`]).
    pub(crate) annotations: Option<SceneAnnotations>,
    /// The post-processing of the frame, once the output had any.
    pub(crate) post: Option<ScenePost>,
    /// While the cube shows on the output: what it draws ([`SceneLayer::Overview`]).
    pub(crate) cube: Option<SceneCube>,
    /// While a declared overview mode shows on the output: what it draws
    /// ([`SceneLayer::Overview`]; `elements::declared`).
    pub(crate) declared: Option<super::declared::SceneDeclared>,
    /// The surfaces the planes may scan out, once the plane policy tried the frame's
    /// candidates ([`SceneSnapshot::scanout_facts`]); `None`: no surface is offered to a plane.
    pub(crate) scanout: Option<ScanoutTarget>,
    /// Plane-only encoded pixels. The renderer still draws the original cursor on refusal.
    pub(crate) hdr_cursor: Option<smithay::backend::renderer::element::memory::MemoryBuffer>,
    /// Where its surfaces' colors are found (`app::color`'s plans); `None`: every surface
    /// is untagged. The output's drawing color is who draws it's ([`SceneColor`]).
    pub(crate) surface_colors: Option<Rc<dyn SurfaceColors>>,
}

/// The surfaces whose elements a frame offers to the planes (m5a-tables 1.3, ADR-028
/// decision 5): their elements are `Kind::ScanoutCandidate`s, every other surface's
/// `Kind::Unspecified`. Only the plane policy's verdicts make one: a tried primary candidate
/// and the overlay candidates it tried.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScanoutTarget(Vec<WlSurface>);

impl ScanoutTarget {
    /// Offers `surface` to the planes.
    #[cfg(test)]
    pub(crate) fn new(surface: WlSurface) -> Self {
        Self(vec![surface])
    }

    /// Offers `surfaces` to the planes; `None` without one.
    pub(crate) fn of(surfaces: impl IntoIterator<Item = WlSurface>) -> Option<Self> {
        let surfaces: Vec<WlSurface> = surfaces.into_iter().collect();
        (!surfaces.is_empty()).then_some(Self(surfaces))
    }

    /// The kind of each surface of a tree: a scanout candidate for the target's, unspecified
    /// for the others. The tree's walk hands each surface's data only, so the targets are
    /// known by the addresses of their data, which live as long as their surfaces.
    fn kind(&self) -> KindEvaluation {
        let targets: Vec<usize> = self
            .0
            .iter()
            .map(|surface| with_states(surface, |states| std::ptr::from_ref(states).addr()))
            .collect();
        KindEvaluation::from(move |states: &SurfaceData| {
            if targets.contains(&std::ptr::from_ref(states).addr()) {
                Kind::ScanoutCandidate
            } else {
                Kind::Unspecified
            }
        })
    }
}

/// The kind of the surfaces of a tree when `scanout` is the frame's target, if any.
fn surface_kind(scanout: Option<&ScanoutTarget>) -> KindEvaluation {
    scanout.map_or(
        KindEvaluation::Static(Kind::Unspecified),
        ScanoutTarget::kind,
    )
}

/// What the plane policy reads of a frame of the scene (m5a-tables 1.1), and the surfaces its
/// candidates are.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScanoutFacts {
    pub(crate) frame: FrameFacts,
    /// The surface of [`FrameFacts::primary_candidate`].
    pub(crate) primary: Option<WlSurface>,
    /// The first scene check that ruled out a primary candidate, or `None` if one exists.
    pub(crate) primary_block: Option<&'static str>,
    /// The surfaces of [`FrameFacts::overlay_candidates`], in their order.
    pub(crate) overlays: Vec<OverlayCandidate>,
}

/// A surface the overlay planes may be offered, and where its element shows on the output.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OverlayCandidate {
    pub(crate) surface: WlSurface,
    pub(crate) place: Rectangle<i32, Physical>,
}

impl SceneSnapshot {
    /// What the plane policy reads of the frame of this scene on `out`, its cursor `cursor`
    /// (the cursor's facts are the cursor's own, m5a-tables 2), whether a cursor of the
    /// policy's decorates it (m6-plan 4.8): whether a backdrop reads the
    /// framebuffer, whether a post pass warps the scene, the primary candidate
    /// ([`Self::primary_candidate`]) and the overlay candidates, the surfaces that `video`
    /// says look like video ([`Self::overlay_candidates`]); a candidate's dmabuf with what
    /// `color` says of it, given the surface's data and the buffer's format (whether it may
    /// bypass composition as it is, ADR-029 decision 27).
    pub(crate) fn scanout_facts(
        &self,
        out: &OutputFrame,
        cursor: CursorFacts,
        video: &dyn Fn(&WlSurface) -> bool,
        color: &SourceColor<'_>,
    ) -> ScanoutFacts {
        let mut facts = self.primary_scanout_facts(out, cursor, color);
        (facts.overlays, facts.frame.overlay_candidates) = self
            .overlay_candidates(out, facts.primary.as_ref(), video, color)
            .into_iter()
            .unzip();
        facts
    }

    pub(crate) fn primary_scanout_facts(
        &self,
        out: &OutputFrame,
        cursor: CursorFacts,
        color: &SourceColor<'_>,
    ) -> ScanoutFacts {
        let (primary, candidate, primary_block) = match self.primary_candidate(out, color) {
            Ok((surface, facts)) => (Some(surface), Some(facts), None),
            Err(reason) => (None, None, Some(reason)),
        };
        ScanoutFacts {
            frame: FrameFacts {
                framebuffer_effect: self
                    .overlays
                    .iter()
                    .any(|o| matches!(o, SceneOverlay::Backdrop(_))),
                post_pass: self.post.as_ref().is_some_and(|post| post.warp.is_some()),
                cursor,
                cursor_decoration: self.cursor_decoration.as_ref().is_some_and(|d| !d.replaces),
                primary_candidate: candidate,
                overlay_candidates: Vec::new(),
            },
            primary,
            primary_block,
            overlays: Vec::new(),
        }
    }

    /// The surfaces the overlay planes may be offered on `out` (m5a-tables 1.3 row 6,
    /// m5a-plan 3 の 6 (b)), the largest on the output first: of each window's tree (a
    /// Wayland toplevel's), the surfaces that show on the output and that `video` says look
    /// like video, but `primary` (the primary candidate). None while the session is locked
    /// (no window is drawn). Each with what the plane policy reads of it: its own buffer and
    /// its window's effects and layer.
    fn overlay_candidates(
        &self,
        out: &OutputFrame,
        primary: Option<&WlSurface>,
        video: &dyn Fn(&WlSurface) -> bool,
        color: &SourceColor<'_>,
    ) -> Vec<(OverlayCandidate, SourceFacts)> {
        if self.lock.is_some() {
            return Vec::new();
        }
        let size = out.physical_size();
        let output = Rectangle::from_size((size.w(), size.h()).into());
        let scale = render_scale_to_smithay(out.scale());
        let mut candidates: Vec<(OverlayCandidate, SourceFacts, i64)> = Vec::new();
        for w in &self.windows {
            if w.client_radii() != Radii::SQUARE {
                continue;
            }
            let (Some(toplevel), Ok(origin)) = (w.window.toplevel(), w.tree_origin(out)) else {
                continue;
            };
            for placed in PlacedSurface::of_tree(toplevel.wl_surface(), origin, scale, color) {
                let Some(shown) = placed.geometry.intersection(output) else {
                    continue;
                };
                if Some(&placed.surface) == primary || !video(&placed.surface) || placed.faded {
                    continue;
                }
                let facts = SourceFacts {
                    buffer: placed.buffer,
                    visual_identity: w.visual.is_none() && w.crossfade.is_none(),
                    uses_layer: w.layer.is_some(),
                    lock_surface: false,
                };
                let candidate = OverlayCandidate {
                    surface: placed.surface,
                    place: placed.geometry,
                };
                candidates.push((
                    candidate,
                    facts,
                    i64::from(shown.size.w) * i64::from(shown.size.h),
                ));
            }
        }
        candidates.sort_by_key(|(_, _, area)| std::cmp::Reverse(*area));
        candidates
            .into_iter()
            .map(|(candidate, facts, _)| (candidate, facts))
            .collect()
    }

    /// The surface the primary plane may scan out on `out`, and what the plane policy reads
    /// of it (m5a-tables 1.3 rows 1–5 and the C2-1 note, J-1854). Smithay tries the primary
    /// plane for the last element left once those behind an opaque one covering the output
    /// are cut, whatever its kind, so the candidate is the one surface that can be that
    /// element: the front-most surface of the front-most fullscreen window's tree (a
    /// Wayland toplevel's; while the session is locked, of the lock surface's tree) that
    /// shows on the output, if its opaque region covers the output and nothing but the cursor
    /// is drawn in front of it (no popup of the window, nothing of the layers over the
    /// fullscreen windows or the lock: [`Self::drawn_in_front`]). Its buffer's facts are
    /// those of every surface of the tree on the output that a plane could scan out: one of
    /// them that may not bypass composition (`color`) makes the candidate's.
    fn primary_candidate(
        &self,
        out: &OutputFrame,
        color: &SourceColor<'_>,
    ) -> Result<(WlSurface, SourceFacts), &'static str> {
        let (root, origin, mut facts) = match &self.lock {
            Some(lock) => {
                if self.drawn_in_front(SceneLayer::Lock) {
                    return Err("obscured");
                }
                let tree = lock.surface.as_ref().ok_or("missing_surface")?;
                let origin = point_to_smithay(out.snap(tree.loc).map_err(|_| "invalid_origin")?);
                let facts = SourceFacts {
                    buffer: SourceBuffer::NotDmabuf,
                    visual_identity: true,
                    uses_layer: false,
                    lock_surface: true,
                };
                (tree.surface.clone(), origin, facts)
            }
            None => {
                if self.drawn_in_front(SceneLayer::Fullscreen) {
                    return Err("obscured");
                }
                let w = self
                    .windows
                    .first()
                    .filter(|_| self.fullscreen > 0)
                    .ok_or("no_fullscreen")?;
                if w.client_radii() != Radii::SQUARE {
                    return Err("rounded_corners");
                }
                let toplevel = w.window.toplevel().ok_or("missing_surface")?;
                if PopupManager::popups_for_surface(toplevel.wl_surface())
                    .next()
                    .is_some()
                {
                    return Err("popup");
                }
                let facts = SourceFacts {
                    buffer: SourceBuffer::NotDmabuf,
                    visual_identity: w.visual.is_none() && w.crossfade.is_none(),
                    uses_layer: w.layer.is_some(),
                    lock_surface: false,
                };
                (
                    toplevel.wl_surface().clone(),
                    w.tree_origin(out).map_err(|_| "invalid_origin")?,
                    facts,
                )
            }
        };
        let size = out.physical_size();
        let output = Rectangle::from_size((size.w(), size.h()).into());
        let shown: Vec<PlacedSurface> =
            PlacedSurface::of_tree(&root, origin, render_scale_to_smithay(out.scale()), color)
                .into_iter()
                .filter(|placed| placed.geometry.overlaps(output))
                .collect();
        let (front, behind) = shown.split_first().ok_or("no_visible_buffer")?;
        if !front.covers(output) {
            return Err(if front.geometry.contains_rect(output) {
                "nonopaque"
            } else {
                "geometry"
            });
        }
        facts.buffer = match front.buffer {
            SourceBuffer::Dmabuf(ScanoutEligibility::Eligible) => behind
                .iter()
                .map(|placed| placed.buffer)
                .find(|buffer| {
                    matches!(
                        buffer,
                        SourceBuffer::Dmabuf(ScanoutEligibility::Ineligible(_))
                    )
                })
                .unwrap_or(front.buffer),
            buffer => buffer,
        };
        Ok((front.surface.clone(), facts))
    }

    /// Whether the scene draws anything but the cursor in front of `layer` (the fullscreen
    /// windows' or the lock's, [`SceneLayer::FRONT_TO_BACK`]): the post pass's marker, the
    /// start's fade, the debug overlays and a drag's icon in front of both, and in front of
    /// the fullscreen windows also annotate's lines, the input method's popups, the overlay
    /// layer's panels and the ghosts of those that unmapped, and an overview mode.
    fn drawn_in_front(&self, layer: SceneLayer) -> bool {
        let over_all = self.post.is_some()
            || self.fade.is_some()
            || !self.overlays.is_empty()
            || self.drag_icon.is_some();
        over_all
            || (layer == SceneLayer::Fullscreen
                && (self
                    .annotations
                    .as_ref()
                    .is_some_and(|a| !a.marks.is_empty())
                    || !self.ime_popups.is_empty()
                    || self.layers.iter().any(|l| l.layer == SceneLayer::Overlay)
                    || !self.overlay_ghosts.is_empty()
                    || self.overview.is_some()
                    || self.cube.is_some()
                    || self
                        .declared
                        .as_ref()
                        .is_some_and(super::declared::SceneDeclared::draws_in_front)))
    }
}

/// One surface of a tree where Smithay's element of it lies on an output
/// (`render_elements_from_surface_tree`, `WaylandSurfaceRenderElement::geometry` and
/// `opaque_regions`): its physical geometry and opaque regions, and its buffer as far as
/// scanout cares.
#[derive(Clone, Debug)]
struct PlacedSurface {
    surface: WlSurface,
    geometry: Rectangle<i32, Physical>,
    /// On the output, as the frame reads them ([`SurfaceElement`]'s).
    opaque: Vec<Rectangle<i32, Physical>>,
    buffer: SourceBuffer,
    /// Drawn at an alpha-modifier under 1 (wp_alpha_modifier_v1): it covers nothing, and a
    /// plane would show it at full alpha.
    faded: bool,
}

impl PlacedSurface {
    /// The surfaces of the tree of `root` with a buffer, front to back, the tree's origin at
    /// `origin` at `scale`, as Smithay places their elements; their dmabufs with what
    /// `color` says of them.
    fn of_tree(
        root: &WlSurface,
        origin: SmithayPoint<i32, Physical>,
        scale: Scale<f64>,
        color: &SourceColor<'_>,
    ) -> Vec<Self> {
        let view = |states: &SurfaceData| {
            states
                .data_map
                .get::<RendererSurfaceStateUserData>()
                .and_then(|data| data.lock().ok()?.view())
        };
        let mut placed = Vec::new();
        with_surface_tree_downward(
            root,
            origin.to_f64(),
            |_, states, location| match view(states) {
                Some(view) => {
                    TraversalAction::DoChildren(*location + view.offset.to_f64().to_physical(scale))
                }
                None => TraversalAction::SkipChildren,
            },
            |surface, states, location| {
                let Some(data) = states.data_map.get::<RendererSurfaceStateUserData>() else {
                    return;
                };
                let Ok(data) = data.lock() else {
                    return;
                };
                let (Some(view), Some(buffer)) = (data.view(), data.buffer()) else {
                    return;
                };
                let location = *location + view.offset.to_f64().to_physical(scale);
                let corner = location.to_i32_round();
                let extent = |size: SmithaySize<i32, Logical>| {
                    ((size.to_f64().to_physical(scale).to_point() + location).to_i32_round()
                        - corner)
                        .to_size()
                };
                let geometry = Rectangle::new(corner, extent(view.dst));
                let alpha = states
                    .cached_state
                    .get::<AlphaModifierSurfaceCachedState>()
                    .current()
                    .multiplier_f32()
                    .unwrap_or(1.0);
                let opaque = if alpha < 1.0 {
                    Vec::new()
                } else {
                    data.opaque_regions()
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|r| {
                            let claimed = Rectangle::new(
                                r.loc.to_physical_precise_round(scale) + corner,
                                extent(r.size),
                            );
                            surely_opaque(claimed, geometry, scale)
                        })
                        .collect()
                };
                placed.push(Self {
                    surface: surface.clone(),
                    geometry,
                    opaque,
                    buffer: source_buffer(states, buffer, color),
                    faded: alpha < 1.0,
                });
            },
            |_, _, _| true,
        );
        placed
    }

    /// Whether its opaque regions cover all of `output`.
    fn covers(&self, output: Rectangle<i32, Physical>) -> bool {
        Rectangle::subtract_rects_many([output], self.opaque.iter().copied()).is_empty()
    }
}

/// What decides whether a surface's buffer may bypass composition as it is, given the
/// surface's data and the buffer's format (`app::color::scanout_eligibility`).
pub(crate) type SourceColor<'a> = dyn Fn(&SurfaceData, Fourcc) -> ScanoutEligibility + 'a;

/// What `buffer`, shown by the surface of `states`, is, as far as scanout cares.
fn source_buffer(states: &SurfaceData, buffer: &WlBuffer, color: &SourceColor<'_>) -> SourceBuffer {
    match get_dmabuf(buffer) {
        Ok(dmabuf) => SourceBuffer::Dmabuf(color(states, dmabuf.format().code)),
        Err(_) => SourceBuffer::NotDmabuf,
    }
}

/// What the cube draws on its output (m4-plan E12): its faces seen, nearest first, over its
/// background over the whole output (opaque: nothing behind it is drawn).
#[derive(Debug)]
pub(crate) struct SceneCube {
    pub(crate) background: SceneCover,
    /// Nearest first.
    pub(crate) faces: Vec<SceneFace>,
}

/// A face of the cube (m4-plan E12): a group's windows over the output's bottom and
/// background panels over black, where they rest on the output, mapped onto the output by
/// `map` (of its physical space), darkened by `brightness`, and cut off at the output's
/// edges.
#[derive(Debug)]
pub(crate) struct SceneFace {
    /// The overview's namespace its elements are named in
    /// ([`EffectNamespace::overview`]): one per face.
    pub(crate) part: usize,
    pub(crate) map: koke_geom::Homography<OutputPhysical, OutputPhysical>,
    /// In (0, 1]: multiplies its colors (not their alpha).
    pub(crate) brightness: f32,
    /// The element of its black keeps this id.
    pub(crate) fill: Id,
    /// Front to back, as they rest ([`SceneWindow::visual`] is `None`).
    pub(crate) windows: Vec<SceneWindow>,
}

/// The post-processing of an output's frame (m4-plan E17, E18; ADR-027 decision 12): what
/// its encodes show the scene through (`None`: nothing, any more: for a while after its warp
/// ended), and its marker: an element over all of the output that draws nothing, whose change
/// damages all of it, so that each change of the warp brings a frame, each frame drawn
/// through a warp tells the display target that every pixel changed (its encodes rewrote
/// them: a nested host and a panel's damage clips show only what is damaged), and a buffer a
/// warped frame left is encoded again.
#[derive(Clone, Debug)]
pub(crate) struct ScenePost {
    pub(crate) warp: Option<PostWarp>,
    pub(crate) marker: Id,
    /// Changes with every scene built through a warp, and as the warp ends.
    pub(crate) commit: CommitCounter,
}

/// How an output's frame shows its scene (koke-render's `Warp`), in global logical
/// coordinates.
#[derive(Copy, Clone, Debug, PartialEq)]
pub(crate) enum PostWarp {
    /// Magnified by `factor` about `center` (Wayfire's zoom), sampled nearest or linearly.
    Zoom {
        center: Point<f64, GlobalLogical>,
        factor: f64,
        nearest: bool,
    },
    /// A fisheye lens of `radius` logical pixels about `center`, magnifying by `zoom` at its
    /// middle.
    Fisheye {
        center: Point<f64, GlobalLogical>,
        radius: f64,
        zoom: f64,
    },
}

impl DrawnBits for PostWarp {
    fn feed<H: std::hash::Hasher>(&self, h: &mut H) {
        match self {
            Self::Zoom {
                center,
                factor,
                nearest,
            } => {
                h.write_u8(0);
                center.feed(h);
                factor.feed(h);
                nearest.feed(h);
            }
            Self::Fisheye {
                center,
                radius,
                zoom,
            } => {
                h.write_u8(1);
                center.feed(h);
                radius.feed(h);
                zoom.feed(h);
            }
        }
    }
}

impl PostWarp {
    /// The warp on the framebuffer of the output of `frame`: its center where the output
    /// shows it, its radius in the output's pixels. `None` if the center does not map.
    pub(crate) fn on(&self, frame: &OutputFrame) -> Option<koke_render::Warp> {
        let k = frame.scale().as_f64();
        let origin = frame.origin();
        let size = frame.physical_size();
        let physical = koke_geom::Size::new(f64::from(size.w()), f64::from(size.h())).ok()?;
        let map = frame.transform().physical_to_framebuffer(physical);
        let on = |p: Point<f64, GlobalLogical>| {
            map.map(Point::<f64, OutputPhysical>::new(
                (p.x() - f64::from(origin.x())) * k,
                (p.y() - f64::from(origin.y())) * k,
            ))
            .ok()
        };
        Some(match *self {
            PostWarp::Zoom {
                center,
                factor,
                nearest,
            } => koke_render::Warp::Zoom {
                center: on(center)?,
                factor,
                filter: if nearest {
                    koke_render::ops::Filter::Nearest
                } else {
                    koke_render::ops::Filter::Linear
                },
            },
            PostWarp::Fisheye {
                center,
                radius,
                zoom,
            } => koke_render::Warp::Fisheye {
                center: on(center)?,
                radius: radius * k,
                zoom,
            },
        })
    }
}

/// The lines annotate drew on an output (m4-plan E19), oldest first, all of one width and
/// color.
#[derive(Clone, Debug)]
pub(crate) struct SceneAnnotations {
    pub(crate) marks: Vec<SceneMark>,
    /// In logical pixels.
    pub(crate) width: f64,
    /// Premultiplied, in the blend space.
    pub(crate) color: Color32F,
}

/// One piece of a line, in global logical coordinates. Its element keeps `id`.
#[derive(Clone, Debug)]
pub(crate) struct SceneMark {
    pub(crate) id: Id,
    pub(crate) from: Point<f64, GlobalLogical>,
    pub(crate) to: Point<f64, GlobalLogical>,
}

/// What an overview mode draws on its output (m4-plan E9, E13): its windows drawn small,
/// each from its thumbnail, over a backdrop.
#[derive(Debug, Clone)]
pub(crate) struct SceneOverview {
    /// A color over the whole output, behind the windows; opaque, nothing behind it is
    /// drawn (expo's background), else the scene shows through (the switcher's dimming).
    pub(crate) backdrop: Option<SceneCover>,
    /// Front to back.
    pub(crate) windows: Vec<SceneMiniature>,
}

impl SceneOverview {
    /// Whether nothing behind it shows: its backdrop is opaque.
    pub(crate) fn hides_behind(&self) -> bool {
        self.backdrop
            .as_ref()
            .is_some_and(|cover| cover.color.a() >= 1.0)
    }
}

/// A window an overview mode draws small: where it rests, mapped by `scale` and `offset`
/// (a point `p` of the desktop is drawn at `p · scale + offset`), tinted, from its thumbnail
/// (which the frame's preparation resolves: [`SceneMiniature::thumbnail`]).
#[derive(Debug, Clone)]
pub(crate) struct SceneMiniature {
    pub(crate) window: Window,
    /// Names its thumbnail's element across frames (in the overview's namespace `part`).
    pub(crate) id: Id,
    /// The overview's namespace its elements are named in: a window the mode shows more
    /// than once (a window of no group, in each of expo's tiles) in one namespace each.
    pub(crate) part: usize,
    /// Where the top-left corner of its geometry rests (as [`SceneWindow::loc`]).
    pub(crate) loc: Point<f64, GlobalLogical>,
    pub(crate) scale: f64,
    pub(crate) offset: Point<f64, GlobalLogical>,
    /// Multiplies its premultiplied colors channel by channel: a brightness `b` at an alpha
    /// `a` is `[b·a, b·a, b·a, a]`.
    pub(crate) tint: [f32; 4],
    /// The decoration kokeWM draws around its geometry, if it decorates the window: its
    /// thumbnail shows it (`app::ui::paint::cards`; judgment-log 142).
    pub(crate) decoration: Option<SceneDecoration>,
    /// Its thumbnail, once the frame's preparation resolved it; not drawn otherwise.
    pub(crate) thumbnail: Option<SceneThumbnail>,
}

/// A window's thumbnail as a frame draws it: the renderer's thumbnail `key`, whose contents
/// show `rest` (where the window's surfaces rest on the desktop), and a count that changes
/// with them.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SceneThumbnail {
    pub(crate) key: ThumbnailKey,
    pub(crate) rest: Rect<f64, GlobalLogical>,
    pub(crate) revision: u64,
    /// The decodes of the surfaces of the layer it copied (K1-2): what its adaptation is
    /// made from, also while it waits for its turn to be drawn again and its window shows
    /// other colors already.
    pub(crate) decodes: Vec<SurfaceDecode>,
}

/// A black cover over a whole output, at `alpha` (m4-plan E4: the start's fade). Its element
/// keeps `id`; its alpha is drawn by the damage tracker's comparison.
#[derive(Clone, Debug)]
pub(crate) struct SceneFade {
    pub(crate) id: Id,
    pub(crate) alpha: f64,
}

/// Names one output's effect elements apart from the plain elements they draw and from the
/// other outputs' (ADR-027 decision 2): an effect element's id is its plain element's (the
/// surface or decoration piece it draws: its target) in the output's namespace.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct EffectNamespace(usize);

impl EffectNamespace {
    /// The namespace of output `id`'s effect elements.
    pub(crate) fn of(id: OutputId) -> Self {
        Self(usize::try_from(id.0).unwrap_or(usize::MAX))
    }

    /// The namespace `part` (below [`OVERVIEW_PARTS`]; a larger one is the last) of the
    /// elements of the output's overview mode (m4-plan E9, E12, E13): its windows' thumbnails and
    /// decorations (the cube's: its windows' own elements), apart from the same windows'
    /// elements below and from its other parts.
    pub(crate) fn overview(self, part: usize) -> Self {
        let part = part.min(OVERVIEW_PARTS - 1);
        Self(
            self.0
                .saturating_mul(OVERVIEW_PARTS)
                .saturating_add(part)
                .saturating_add(OVERVIEW_NAMESPACES),
        )
    }

    /// The id of the effect element that draws the plain element `plain`.
    pub(super) fn id(self, plain: &Id) -> Id {
        plain.namespaced(self.0)
    }
}

/// Where the overview modes' namespaces start: past every output's own.
const OVERVIEW_NAMESPACES: usize = 1 << 24;
/// How many namespaces an output's overview mode has (expo's tiles: Wayfire's grid has 12).
pub(crate) const OVERVIEW_PARTS: usize = 256;

/// What a capture's own offscreen shows (ADR-010 decisions 5 and 10): a window, or the
/// cursor's own image. Data only; the offscreen's corner is the global origin.
#[derive(Clone, Debug)]
pub(crate) enum CaptureContent {
    /// A window's surfaces (its popups included), its geometry's corner at the offscreen's.
    Window(Window),
    /// The cursor's image (a theme's, or a client's surface tree), placed by its `loc`.
    Cursor(SceneCursor),
    /// The picture of a cursor of the policy's (`[capture] policy_cursor = "image"`:
    /// judgment-log 140), stretched over its `rect` as the cursor tile stretches it, with the
    /// plain cursor's image in front of it for one that decorates the plain cursor.
    PolicyCursor {
        picture: SceneCursorDecoration,
        plain: Option<SceneCursor>,
    },
}

/// The layers of an output's scene. [`SceneLayer::FRONT_TO_BACK`] is the one order the
/// outputs draw in and the pointer hits in (m2-plan 3.16).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SceneLayer {
    /// [`SceneSnapshot::cursor`], and under it [`SceneSnapshot::drag_icon`].
    Cursor,
    /// [`SceneSnapshot::fade`]: the black kokeWM's start fades in from, over all but the
    /// cursor.
    Fade,
    /// [`SceneSnapshot::overlays`]: what the `--debug-*` flags draw.
    DebugOverlays,
    /// [`SceneSnapshot::lock`]: the output's lock surface over its cover. Nothing behind
    /// it is drawn.
    Lock,
    /// [`SceneSnapshot::annotations`]: annotate's lines, over every client's surface.
    Annotations,
    /// [`SceneSnapshot::ime_popups`]: the input method's candidate popups, above the
    /// overlay panels too (a launcher there shows its candidates over itself).
    ImePopup,
    /// The panels of layer-shell's overlay layer.
    Overlay,
    /// [`SceneSnapshot::overview`] and [`SceneSnapshot::cube`]: an overview mode, over the
    /// windows and the top panels; nothing behind an opaque backdrop is drawn.
    Overview,
    /// The fullscreen windows in front of the others on their output
    /// ([`SceneSnapshot::fullscreen`]).
    Fullscreen,
    /// The panels of layer-shell's top layer.
    Top,
    /// [`SceneSnapshot::snap_preview`]: above the windows, under the panels.
    SnapPreview,
    /// [`SceneSnapshot::windows`]: each with its popups and decoration.
    Windows,
    /// The panels of layer-shell's bottom layer.
    Bottom,
    /// The panels of layer-shell's background layer.
    Background,
}

impl SceneLayer {
    /// Every layer, front to back.
    pub(crate) const FRONT_TO_BACK: [SceneLayer; 14] = [
        Self::Cursor,
        Self::Fade,
        Self::DebugOverlays,
        Self::Lock,
        Self::Annotations,
        Self::ImePopup,
        Self::Overlay,
        Self::Overview,
        Self::Fullscreen,
        Self::Top,
        Self::SnapPreview,
        Self::Windows,
        Self::Bottom,
        Self::Background,
    ];

    /// Whether the pointer can be on what the layer shows (not on the cursor, the start's
    /// fade, the debug overlays, annotate's lines nor the snap preview; an overview mode
    /// hits what it shows itself, as it owns the pointer).
    pub(crate) fn hittable(self) -> bool {
        !matches!(
            self,
            Self::Cursor
                | Self::Fade
                | Self::DebugOverlays
                | Self::Annotations
                | Self::SnapPreview
                | Self::Overview
        )
    }
}

/// What an output shows while the session is locked: its lock surface, if the lock gave it
/// one, over a cover of the whole output.
#[derive(Clone, Debug)]
pub(crate) struct SceneLock {
    pub(crate) surface: Option<SceneSurface>,
    pub(crate) cover: SceneCover,
}

/// An opaque color over a whole output. Its element keeps `id` across frames: another color
/// comes with another id.
#[derive(Clone, Debug)]
pub(crate) struct SceneCover {
    pub(crate) id: Id,
    pub(crate) color: Color32F,
}

/// A translucent rectangle where the window the user moves would go if dropped now (the
/// usable area of the output a drop maximizes it on), with a border inside its edge. Its
/// elements keep `id` (the fill) and `border_id` while it stays.
#[derive(Clone, Debug)]
pub(crate) struct SceneSnapPreview {
    pub(crate) id: Id,
    pub(crate) border_id: Id,
    pub(crate) rect: Rect<f64, GlobalLogical>,
    /// The fill's color, premultiplied, in the blend space.
    pub(crate) color: Color32F,
    /// The border's color, likewise.
    pub(crate) border: Color32F,
    /// The border's width in logical pixels; none at 0.
    pub(crate) border_width: f64,
}

/// A layer-shell surface (a panel, a wallpaper, a launcher) and its popups.
#[derive(Clone, Debug)]
pub(crate) struct SceneLayerSurface {
    /// The scene's layer it is drawn in: [`SceneLayer::Overlay`], [`SceneLayer::Top`],
    /// [`SceneLayer::Bottom`] or [`SceneLayer::Background`].
    pub(crate) layer: SceneLayer,
    pub(crate) surface: LayerSurface,
    /// Where the surface's (0, 0) goes.
    pub(crate) loc: Point<f64, GlobalLogical>,
    /// In [0, 1]: it fades as it maps (m4-plan E4).
    pub(crate) alpha: f64,
    /// Its raw layer at the output's scale, for a panel a cube's face shows whose surfaces
    /// no plane draws as they are (`app::window_layers` attaches it); `None`: its surfaces
    /// one by one.
    pub(crate) raw_layer: Option<SceneWindowLayer>,
}

/// A closed window's ghost (M4 N4): the renderer's snapshot `key` of its last contents (in
/// the top-left `content` of the snapshot's texture), drawn over `drawn` at `alpha`. Its
/// element keeps `id` (in the output's namespace) while the ghost lasts; its decoration's
/// glasses are drawn behind it ([`SceneGhostGlass`]; judgment-log 139).
#[derive(Clone, Debug)]
pub(crate) struct SceneGhost {
    pub(crate) key: SnapshotKey,
    pub(crate) id: Id,
    pub(crate) content: smithay::utils::Size<i32, BufferCoords>,
    pub(crate) drawn: Rect<f64, GlobalLogical>,
    /// In (0, 1].
    pub(crate) alpha: f32,
    /// The decodes of the snapshot's surfaces as it was taken: it is adapted to the output
    /// as its window was (m5b-plan 4.2's table of roots, a snapshot's seed).
    pub(crate) decodes: Vec<SurfaceDecode>,
    /// Its decoration's glasses on the output's frame.
    pub(crate) glass: SceneGhostGlass,
    /// Its window's client box in its image (the image's px) and its rounded corners, for an
    /// image of the window's surfaces as they are: only that box is drawn, through them
    /// (UB4-7's rest: a ghost not dressed in its decoration); `None`: its image whole.
    pub(crate) clip: Option<ClientClip>,
}

impl SceneGhost {
    /// The same ghost holding `glasses`, its decoration's as its image holds them, made and
    /// drawn under its map on `out` ([`Self::glass_map`]), which is made here once for the
    /// frame (J-10227: a glass made under a map is drawn under that same map alone).
    pub(crate) fn with_glasses(self, glasses: Rc<[GhostGlass]>, out: &OutputFrame) -> Self {
        let map = if glasses.is_empty() {
            None
        } else {
            self.glass_map(out)
        };
        Self {
            glass: SceneGhostGlass {
                glasses,
                map,
                pieces: None,
            },
            ..self
        }
    }

    /// Where its image is drawn on `out`, from the image's px to the output's physical px (its
    /// element's geometry: [`ghost_elements`]), at its alpha; `None` where it is not drawn.
    pub(crate) fn glass_map(&self, out: &OutputFrame) -> Option<GlassMap> {
        let geometry = out.rect_to_physical(self.drawn).ok()?;
        let (w, h) = (self.content.w, self.content.h);
        if geometry.is_empty() || w <= 0 || h <= 0 {
            return None;
        }
        let scaled = Affine2::scaling(
            f64::from(geometry.width()) / f64::from(w),
            f64::from(geometry.height()) / f64::from(h),
        );
        let moved = Affine2::translation(f64::from(geometry.left()), f64::from(geometry.top()));
        Some(GlassMap {
            map: scaled.then(&moved),
            alpha: self.alpha,
        })
    }
}

/// A closed window's ghost's glasses on one output's frame (judgment-log 139): those of its
/// window's decoration as its image holds them, where it lay at the close; how its image is
/// drawn there, which they are made and drawn under; and the pieces the frame made of them.
/// None for the ghost of a window kokeWM does not decorate, of a panel, or whose image could
/// not be drawn with its decoration.
#[derive(Clone, Debug, Default)]
pub(crate) struct SceneGhostGlass {
    pub(crate) glasses: Rc<[GhostGlass]>,
    /// The ghost's map from its image's px to the output's, at its alpha
    /// ([`SceneGhost::glass_map`]); `None`: none drawn.
    pub(crate) map: Option<GlassMap>,
    /// The glasses' pieces as the frame's preparation made and admitted them (a
    /// `Vec<UiPiece<T>>` of the renderer's texture `T`: `app::ui::paint::frames`), front to
    /// back; `None`: none to draw.
    pub(crate) pieces: Option<Rc<dyn Any>>,
}

impl SceneGhostGlass {
    /// The ids the output keeps the blurs of the glasses the frame admitted under (of the
    /// renderer's texture `T`), front to back: the ghost's own (judgment-log 145).
    pub(crate) fn admitted_ids<T: 'static>(&self) -> Vec<u64> {
        self.pieces
            .as_ref()
            .and_then(|pieces| pieces.downcast_ref::<Vec<UiPiece<T>>>())
            .into_iter()
            .flatten()
            .filter_map(|piece| match piece {
                UiPiece::Glass(glass) => Some(glass.glass_ids()),
                _ => None,
            })
            .flatten()
            .collect()
    }
}

/// One window and its global logical position.
#[derive(Debug)]
pub(crate) struct SceneWindow {
    pub(crate) window: Window,
    /// Where the top-left corner of the window geometry goes (as in Smithay's `Space`);
    /// client-side shadows outside the geometry are drawn up and left of it.
    pub(crate) loc: Point<f64, GlobalLogical>,
    /// The decoration kokeWM draws around the geometry, if it decorates the window.
    pub(crate) decoration: Option<SceneDecoration>,
    /// How fx draws the window (never the identity); `None`: as it is, its plain surfaces.
    pub(crate) visual: Option<VisualState>,
    /// The window's raw layer at the output's scale, for a window of several surfaces fx
    /// draws on a mesh (`app::window_layers` attaches it); `None`: its surfaces one by one.
    pub(crate) layer: Option<SceneWindowLayer>,
    /// While grid's crossfade runs (m4-plan E11): its old and new contents.
    pub(crate) crossfade: Option<SceneCrossfade>,
}

impl SceneWindow {
    /// Whether its decoration's glasses blur under its bent layer while fx bends it: not while
    /// a user's shader draws its mesh (the shader the app resolved for the frame is of the
    /// mesh's kind: m7-plan 4.7), which draws the layer alone, the glasses' tints in it (Q29;
    /// judgment-log J-8312).
    pub(crate) fn glass_under_mesh(&self) -> bool {
        !self
            .visual
            .as_ref()
            .is_some_and(|v| shader_draws(v, koke_render::UserVertex::Mesh))
    }

    /// Whether the scene draws its decoration's glasses: where they lie while fx does not draw
    /// the window, under its bent layer while fx bends it on a mesh
    /// ([`Self::glass_under_mesh`]), or mapped with it while fx draws it mapped and seen
    /// ([`Self::glass_map`]; judgment-log 136). Otherwise (fx turns it, a user's shader draws
    /// its plane, it is unseen) its decoration is mapped with it, the tints and not the
    /// glasses (J-9087).
    pub(crate) fn glass_is_drawn(&self) -> bool {
        self.visual.as_ref().is_none_or(|v| {
            v.alpha > 0.0
                && if v.mesh.is_some() || v.squeeze.is_some() {
                    self.glass_under_mesh()
                } else {
                    self.glass_mapped()
                }
        })
    }

    /// How fx draws the window's decoration's glasses mapped with it on `out`, if it does
    /// (judgment-log 136): while it draws the window's frame scaled about its middle and moved
    /// (no mesh, no squeeze, no turn), at its alpha (faded, in grid's crossfade, or opaque),
    /// and no user's shader draws its plane (J-10231, as [`Self::glass_under_mesh`] for a
    /// mesh). Its map is the one the decoration's tints are drawn under ([`effect_map`]), its
    /// alpha theirs: at 0 no glass is made (J-10219).
    pub(crate) fn glass_map(&self, out: &OutputFrame) -> Option<GlassMap> {
        let visual = self.visual.as_ref().filter(|_| self.glass_mapped())?;
        Some(GlassMap {
            map: effect_map(out, visual),
            alpha: visual.alpha as f32,
        })
    }

    /// Whether a user's shader draws the window's client on a plane this frame: fx draws it
    /// on planes (no mesh, no squeeze) at an alpha above 0, and the shader the app resolved
    /// for the frame is a plane's ([`effect_window_elements`] shades its planes then). A
    /// rounded one samples its client through its corners then (`LayerRoot::ShadedClient`:
    /// UB4-2; W7C-R3-9: a window drawn on a mesh, or not at all, asks no such layer).
    pub(crate) fn shaded_on_a_plane(&self) -> bool {
        self.visual.as_ref().is_some_and(|v| {
            v.mesh.is_none()
                && v.squeeze.is_none()
                && v.alpha > 0.0
                && shader_draws(v, koke_render::UserVertex::Plane)
        })
    }

    /// Whether a user's shader draws the window's crossfade this frame: it cross-fades, and
    /// its crossfade's plane (drawn whatever mesh or squeeze its look has, at an alpha above 0)
    /// is shaded by the shader the app resolved, a plane's ([`crossfade_window_elements`];
    /// W8-R3#7). A rounded one samples its new contents through its corners then
    /// (`LayerRoot::ShadedClient`).
    pub(crate) fn shaded_crossfade(&self) -> bool {
        self.crossfade.is_some()
            && self
                .visual
                .as_ref()
                .is_some_and(|v| v.alpha > 0.0 && shader_draws(v, koke_render::UserVertex::Plane))
    }

    /// Whether fx draws the window's glasses mapped with it ([`Self::glass_map`]).
    fn glass_mapped(&self) -> bool {
        self.visual.as_ref().is_some_and(|v| {
            v.mesh.is_none()
                && v.squeeze.is_none()
                && v.rotation == 0.0
                && v.tilt.is_flat()
                && !shader_draws(v, koke_render::UserVertex::Plane)
        })
    }

    /// What the window's own surfaces (its toplevel's tree, not its popups) surely cover on
    /// `out`, the output's physical px, as its frame's elements of them report it: where
    /// Smithay's surface elements are opaque (an opaque region or a buffer without alpha, at
    /// an alpha-modifier of 1), placed as they are ([`PlacedSurface`]) and as the window's
    /// layer places them (made at the tree's origin, moved by whole px: a surface at a
    /// negative half pixel rounds to the next pixel there), both: the frame draws the window
    /// either way (from its layer, or the surfaces as they are where it has none; UB4-3).
    /// None while fx draws the window (its surfaces are not drawn as they are) or where it
    /// cannot be placed.
    pub(crate) fn surely_covered(&self, out: &OutputFrame) -> Vec<Rectangle<i32, Physical>> {
        if self.visual.is_some() || self.crossfade.is_some() {
            return Vec::new();
        }
        let (Some(toplevel), Ok(origin)) = (self.window.toplevel(), self.tree_origin(out)) else {
            return Vec::new();
        };
        let scale = render_scale_to_smithay(out.scale());
        let placed = |at| {
            PlacedSurface::of_tree(toplevel.wl_surface(), at, scale, &|_, _| {
                ScanoutEligibility::Eligible
            })
        };
        let (here, layered) = (placed(origin), placed((0, 0).into()));
        let moved = |r: Rectangle<i32, Physical>| {
            let at = (
                r.loc.x.checked_add(origin.x)?,
                r.loc.y.checked_add(origin.y)?,
            );
            Some(Rectangle::new(at.into(), r.size))
        };
        let covered: Vec<_> = here
            .iter()
            .zip(&layered)
            .flat_map(|(here, layered)| here.opaque.iter().zip(&layered.opaque))
            .filter_map(|(here, layered)| here.intersection(moved(*layered)?))
            .collect();
        let radii = self.client_radii();
        if radii == Radii::SQUARE {
            covered
        } else {
            self.client_geometry(origin, out.scale())
                .map_or_else(Vec::new, |client| rounded_coverage(&covered, client, radii))
        }
    }

    pub(crate) fn client_radii(&self) -> Radii {
        self.decoration
            .as_ref()
            .map_or(Radii::SQUARE, |d| d.ui.client_radii)
    }

    /// The window geometry in physical pixels at the given surface tree origin.
    pub(crate) fn client_geometry(
        &self,
        origin: SmithayPoint<i32, Physical>,
        scale: Scale120,
    ) -> Option<Rectangle<i32, Physical>> {
        super::layer::client_geometry(&self.window, origin, scale).ok()
    }

    pub(crate) fn client_clip(
        &self,
        origin: SmithayPoint<i32, Physical>,
        scale: Scale120,
    ) -> Option<ClientClip> {
        Some(ClientClip {
            rect: self.client_geometry(origin, scale)?,
            radii: self.client_radii(),
        })
    }

    /// Whether the rounded client needs a composited texture instead of a surface plane.
    pub(crate) fn needs_client_layer(&self, scale: Scale120, root: &RootColor) -> bool {
        let Some(toplevel) = self.window.toplevel() else {
            return true;
        };
        let surface = toplevel.wl_surface();
        let origin = (0, 0).into();
        let placed =
            PlacedSurface::of_tree(surface, origin, render_scale_to_smithay(scale), &|_, _| {
                ScanoutEligibility::Eligible
            });
        let [placed] = placed.as_slice() else {
            return true;
        };
        let single_pixel = smithay::backend::renderer::utils::with_renderer_surface_state(
            &placed.surface,
            |state| {
                state.buffer().is_some_and(|buffer| {
                    smithay::wayland::single_pixel_buffer::get_single_pixel_buffer(buffer).is_ok()
                })
            },
        )
        .unwrap_or(false);
        let ycbcr = root
            .surface_draw(&Id::from_wayland_resource(&placed.surface))
            .is_some_and(|(_, color)| color.ycbcr().is_some());
        single_pixel || ycbcr || self.client_geometry(origin, scale) != Some(placed.geometry)
    }

    /// Where the origin of the window's surface tree goes on `out`: its geometry's corner at
    /// [`Self::loc`], snapped to the output's pixel grid.
    pub(crate) fn tree_origin(
        &self,
        out: &OutputFrame,
    ) -> Result<SmithayPoint<i32, Physical>, GeomError> {
        tree_origin_at(&self.window, self.loc, out)
    }
}

/// Where the origin of `window`'s surface tree goes on `out` when its geometry's corner rests
/// at `loc`, snapped to the output's pixel grid ([`SceneWindow::tree_origin`]).
pub(crate) fn tree_origin_at(
    window: &Window,
    loc: Point<f64, GlobalLogical>,
    out: &OutputFrame,
) -> Result<SmithayPoint<i32, Physical>, GeomError> {
    let geometry = global_point_from_smithay(window.geometry().loc).to_f64();
    let surface = Point::new(loc.x() - geometry.x(), loc.y() - geometry.y());
    Ok(point_to_smithay(out.snap(surface)?))
}

/// A window's crossfade on one output's frame (m4-plan E11): its old contents (a snapshot)
/// fading into its new ones (its raw layer), `t` of the way, over its geometry where fx draws
/// it. Its element keeps `id` (in the output's namespace) while the crossfade lasts.
#[derive(Clone, Debug)]
pub(crate) struct SceneCrossfade {
    pub(crate) old: SceneSample,
    /// The window's raw layer, once the runtime drew it for the frame; `None`: the window is
    /// drawn moving as it is.
    pub(crate) new: Option<SceneSample>,
    pub(crate) id: Id,
    /// In [0, 1].
    pub(crate) t: f64,
    /// The window's client box in the old image (its px) and its rounded corners, when the old
    /// contents are the window's surfaces as they are (a declared crossfade's whose mask the
    /// pool refused: UB4-2's rest); `None`: drawn through its corners already, or square.
    pub(crate) old_clip: Option<ClientClip>,
}

/// A part of an image of the renderer (a snapshot, or a layer named for the frame) that an
/// element samples: its key, the part (in its buffer coordinates), and the count of what it
/// shows (its element draws again when that changes; 0 for what never changes).
#[derive(Clone, Debug)]
pub(crate) struct SceneSample {
    pub(crate) key: SnapshotKey,
    pub(crate) src: Rectangle<f64, BufferCoords>,
    pub(crate) revision: u64,
    /// The decodes of the surfaces it shows (a snapshot's, as it was taken; none for a
    /// layer, whose window's are read where it is drawn): what its adaptation is made from
    /// (CP-M5b-0's D-3).
    pub(crate) decodes: Vec<SurfaceDecode>,
}

/// A window's raw layer as a scene samples it (m4-plan E5: a window of several surfaces is
/// bent as one image; or a panel's, on a cube's face): its texture, where it lies, and what
/// it shows.
#[derive(Clone, Debug)]
pub(crate) struct SceneWindowLayer {
    /// Names the element that draws it, for as long as the window has a layer.
    pub(crate) id: Id,
    /// The layer's texture, of the renderer that draws the scene (its `TextureId`): the
    /// elements sample it with that renderer only (another renderer's is not drawn). Its
    /// contents fill its top-left `rect.size`.
    pub(crate) texture: Rc<dyn Any>,
    /// What the layer covers, in the physical space of the window's surface tree at `scale`
    /// (the tree's origin at (0, 0)).
    pub(crate) rect: Rectangle<i32, Physical>,
    /// The scale it was drawn at.
    pub(crate) scale: Scale120,
    /// Changes whenever what it shows changes (its revision): an element that samples it
    /// is drawn again then.
    pub(crate) revision: u64,
}

impl SceneWindowLayer {
    /// Samples only the client rectangle, in the texture's own pixels.
    pub(super) fn sample_client<T: Clone + 'static>(
        &self,
        window: &SceneWindow,
        origin: SmithayPoint<i32, Physical>,
        scale: Scale120,
    ) -> Option<(Rectangle<i32, Physical>, Sampled<T>)> {
        if self.scale != scale {
            return None;
        }
        let client = window.client_geometry(origin, scale)?;
        let texture = self.texture.downcast_ref::<T>()?.clone();
        Some((
            client,
            super::layer::sample_client(texture, self.rect, origin, client)?,
        ))
    }
}

/// The decoration kokeWM draws around a window (m2-plan 3.31; m6-plan 4.2 step 4, U6): its
/// UI decoration ([`SceneUi`]: a tree's, the policy's, the default package's or the
/// emergency frame's, shadow and all).
#[derive(Clone, Debug)]
pub(crate) struct SceneDecoration {
    /// The window's UI decoration.
    pub(crate) ui: SceneUi,
}

/// A window's UI decoration in an output's frame (m6-plan 4.2 step 4, U4): its pieces where
/// they lie on the output, front to back, once the frame's preparation made them
/// (`app::ui::paint::frames`); drawn where the window is, mapped with it while an effect
/// draws it, or bent with it in its bent layer while a mesh bends it (U9). An overview mode
/// or the cube draws none of it (nor the theme's).
#[derive(Clone, Debug)]
pub(crate) struct SceneUi {
    /// The window.
    pub(crate) window: WindowId,
    /// Client corner radii in output physical pixels, before the output transform.
    pub(crate) client_radii: Radii,
    /// An already masked client with its popups composited in blend space.
    pub(crate) client_composite: Option<SceneWindowLayer>,
    /// Its pieces: a `Vec<UiPiece<T>>` of the texture `T` of the renderer that draws the
    /// scene (the pieces of another renderer are not drawn); `None`: nothing to draw yet.
    pub(crate) pieces: Option<Rc<dyn Any>>,
    /// While fx bends the window on a mesh (m6-plan U9; ADR-031 decision 45): its surfaces
    /// and these pieces drawn into one layer (`app::window_layers::bent`), which the mesh
    /// bends instead of both, the layer's rectangle grown by the decoration's reach; `None`:
    /// the pieces are drawn on their own.
    pub(crate) bent: Option<SceneWindowLayer>,
    /// The glasses of the decoration drawn on the mesh under the bent layer (the user's
    /// request of 2026-11-16), front to back; none while it is not bent, a user's shader draws
    /// its mesh ([`SceneWindow::glass_under_mesh`]), or its glasses do not blur (their tints,
    /// in the bent layer, are drawn alone).
    pub(crate) bent_glasses: Vec<SceneBentGlass>,
}

impl SceneUi {
    /// The UI decoration of `window`, its pieces not made yet.
    pub(crate) fn of(window: WindowId) -> Self {
        Self {
            window,
            client_radii: Radii::SQUARE,
            client_composite: None,
            pieces: None,
            bent: None,
            bent_glasses: Vec::new(),
        }
    }
}

/// A glass of a window bent with its decoration ([`SceneUi::bent_glasses`]): its mask (where
/// it lies in the bent layer: a layer of the bent layer's rectangle, its alpha the glass's
/// coverage) and its blur.
#[derive(Clone, Debug)]
pub(crate) struct SceneBentGlass {
    /// The mask; its id names the element that draws the glass.
    pub(crate) mask: SceneWindowLayer,
    /// The blur (its region is the mesh's bounds where it is drawn).
    pub(crate) blur: crate::elements::effect::GlassBlur,
    /// Changes with what the glass draws besides its mask and its mesh: its blur, the
    /// backdrops table of the output's frame (the glass's commit).
    pub(crate) commit: CommitCounter,
}

/// Identifies the cursor or an overlay of one output across frames. Its element keeps its
/// identity while the overlay keeps its key, so that a move or a change of contents is
/// drawn again only where it shows.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct OverlayKey(pub(crate) u64);

/// The capture indicator's badge on an output (m6-plan 4.6 and 3 の 41): a filled circle
/// drawn on the output's scanout alone (`elements::scanout`), never in its scene nor in a
/// capture.
#[derive(Clone, Debug)]
pub(crate) struct SceneIndicator {
    /// Its element's identity, kept while it shows.
    pub(crate) id: Id,
    /// Its center.
    pub(crate) center: Point<f64, GlobalLogical>,
    /// Its radius, in logical pixels.
    pub(crate) radius: f64,
    /// Its color: premultiplied, in the blend space.
    pub(crate) color: Color32F,
}

/// A shape an output draws on its scanout alone (`elements::scanout`), never in its scene
/// nor in a capture: a piece of a pick's cover (m6-plan 4.6).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SceneScanoutShape {
    /// Its element's identity, kept while it shows.
    pub(crate) id: Id,
    pub(crate) shape: ScanoutShape,
}

/// What a [`SceneScanoutShape`] draws, in the desktop's logical pixels; its color is
/// premultiplied, in the blend space.
#[derive(Copy, Clone, Debug, PartialEq)]
pub(crate) enum ScanoutShape {
    /// A filled rectangle, its corners rounded by `radius`.
    Fill {
        rect: Rect<f64, GlobalLogical>,
        radius: f64,
        color: Color32F,
    },
    /// The band `width` wide inside the edge of a rectangle whose corners are rounded by
    /// `radius`.
    Border {
        rect: Rect<f64, GlobalLogical>,
        radius: f64,
        width: f64,
        color: Color32F,
    },
    /// A line `width` wide with round caps.
    Segment {
        from: Point<f64, GlobalLogical>,
        to: Point<f64, GlobalLogical>,
        width: f64,
        color: Color32F,
    },
}

impl ScanoutShape {
    /// The rectangle it lies in (a segment's without its caps).
    pub(crate) fn bounds(&self) -> Option<Rect<f64, GlobalLogical>> {
        match *self {
            Self::Fill { rect, .. } | Self::Border { rect, .. } => Some(rect),
            Self::Segment {
                from, to, width, ..
            } => {
                let r = width / 2.0;
                Rect::from_edges(
                    from.x().min(to.x()) - r,
                    from.y().min(to.y()) - r,
                    from.x().max(to.x()) + r,
                    from.y().max(to.y()) + r,
                )
                .ok()
            }
        }
    }
}

/// Something an output draws above its windows.
#[derive(Clone, Debug)]
pub(crate) enum SceneOverlay {
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "M1b's debug scene draws solids and backdrops; its one image is the cursor"
        )
    )]
    Image(SceneImage),
    Solid(SceneSolid),
    Backdrop(SceneBackdrop),
}

/// The pointer's cursor: an image (a cursor theme's, or the built-in arrow), or a client's
/// cursor surface.
#[derive(Clone, Debug)]
pub(crate) enum SceneCursor {
    Image(SceneImage),
    Surface(SceneSurface),
}

impl SceneCursor {
    /// The same cursor, its place moved by `by`.
    pub(crate) fn moved(self, by: Point<f64, GlobalLogical>) -> Self {
        let add = |at: Point<f64, GlobalLogical>| Point::new(at.x() + by.x(), at.y() + by.y());
        match self {
            Self::Image(image) => Self::Image(SceneImage {
                loc: add(image.loc),
                ..image
            }),
            Self::Surface(tree) => Self::Surface(SceneSurface {
                loc: add(tree.loc),
                ..tree
            }),
        }
    }
}

/// A cursor of the policy's on an output (m6-plan 4.8, ADR-022 decision 14): a picture (an
/// image of the policy's store, or a tree's raster at the output's scale), drawn in the
/// cursor tile instead of the pointer's cursor or under it (`elements::overlay`).
#[derive(Clone, Debug)]
pub(crate) struct SceneCursorDecoration {
    /// Where it shows on the desktop: the picture's logical size, its hotspot on the
    /// pointer.
    pub(crate) rect: Rect<f64, GlobalLogical>,
    /// Whether it shows instead of the pointer's cursor (REPLACE), else under it (DECORATE).
    pub(crate) replaces: bool,
    /// The factor on its (SDR) colors on an HDR output; 1.0 as declared.
    pub(crate) brightness: f64,
    /// Its pixels at their own scale (premultiplied ARGB8888, its `loc` the corner of
    /// `rect`), stretched over `rect` at the output's scale.
    pub(crate) picture: SceneImage,
}

/// A client surface and its subsurfaces drawn as they are, with no role of a window (a
/// cursor surface, the icon of a drag, or an input method's popup).
#[derive(Clone, Debug)]
pub(crate) struct SceneSurface {
    pub(crate) surface: WlSurface,
    /// Where the surface's (0, 0) goes.
    pub(crate) loc: Point<f64, GlobalLogical>,
}

/// A CPU image: 8-bit premultiplied ARGB8888 (`Fourcc::Argb8888`), rows top-down,
/// `4 * size.w()` bytes each, drawn one pixel per physical pixel. New pixels are a new
/// `Rc` (the elements compare the pointer, not the bytes).
#[derive(Clone, Debug)]
pub(crate) struct SceneImage {
    pub(crate) key: OverlayKey,
    pub(crate) pixels: Rc<[u8]>,
    pub(crate) size: Size<i32, koke_geom::Buffer>,
    /// Where the image's top-left corner goes.
    pub(crate) loc: Point<f64, GlobalLogical>,
}

/// A solid rectangle. Its color is premultiplied, in the blend space and unclamped: it
/// reaches the FP16 scene as is.
#[derive(Clone, Debug)]
pub(crate) struct SceneSolid {
    pub(crate) key: OverlayKey,
    pub(crate) rect: Rect<f64, GlobalLogical>,
    pub(crate) color: Color32F,
}

/// A framebuffer effect over `rect`. Its element takes a new id whenever the output's
/// render state is invalidated, so that an invalidated output captures it again.
#[derive(Clone, Debug)]
pub(crate) struct SceneBackdrop {
    pub(crate) key: OverlayKey,
    pub(crate) rect: Rect<f64, GlobalLogical>,
    pub(crate) effect: BackdropEffect,
}

render_elements! {
    /// An element of one output: a window's surface, a backdrop, an image, a solid
    /// rectangle, a shape by its signed distance or the cursor.
    #[derive(Debug)]
    pub(crate) OutputElement<R> where R: EffectRenderer + ImportAll;
    Surface = SurfaceElement<R>,
    /// A surface drawn in a color (m5b-plan 3 の 15).
    ColorSurface = ColorSurfaceElement<R>,
    /// A window's raw layer adapted once (CP-M5b-0's D-2).
    Layer = LayerElement<<R as RendererSuper>::TextureId>,
    Effect = EffectElement<R>,
    Backdrop = BackdropElement,
    Image = ImageElement<<R as RendererSuper>::TextureId>,
    Solid = SolidColorRenderElement,
    Shape = ShapeElement,
    Cursor = CursorElement<R>,
    Ghost = GhostElement<<R as RendererSuper>::TextureId>,
    Plane = SurfacePlane<R>,
    Mesh = WindowMesh<R>,
    /// A plane that samples the renderer's images: a thumbnail (an overview mode's), or a
    /// crossfade's two.
    Picture = PlaneElement<R>,
    /// An element of a window's UI decoration (m6-plan U4).
    Ui = UiElement<R>,
    /// A shape on the output's scanout alone: the capture indicator (m6-plan 4.6).
    Scanout = ScanoutShapeElement,
}

impl<R: EffectRenderer + ImportAll> OutputElement<R> {
    /// The client buffers the element samples: a surface's, a cursor surface tree's, none
    /// for the others.
    pub(crate) fn client_buffers(&self) -> impl Iterator<Item = &Buffer> {
        let (own, cursor) = match self {
            Self::Surface(e) => (Some(e.buffer()), None),
            Self::ColorSurface(e) => (Some(e.buffer()), None),
            Self::Effect(e) => (Some(e.surface.buffer()), None),
            Self::Plane(e) => (Some(&e.buffer), None),
            Self::Mesh(e) => (e.buffer.as_ref(), None),
            Self::Cursor(c) => (None, Some(c.client_buffers())),
            _ => (None, None),
        };
        own.into_iter().chain(cursor.into_iter().flatten())
    }

    /// The ids of the plain elements of the client surfaces the element shows in their stead
    /// (a surface drawn in its color, the surfaces of a window's layer); none for the others.
    pub(crate) fn surfaces_shown_instead(&self) -> &[Id] {
        match self {
            Self::ColorSurface(e) => std::slice::from_ref(e.surface_id()),
            Self::Layer(e) => e.surface_ids(),
            Self::Picture(e) => e.surface_ids(),
            Self::Plane(e) => e.surface_id.as_slice(),
            Self::Effect(e) if e.crop.is_some() => std::slice::from_ref(e.surface.id()),
            _ => &[],
        }
    }

    /// Where the cursor tile shows the element, if it is a cursor (the plain one or a
    /// policy's) that is not offered to the cursor plane: its region of the output
    /// (Physical, before the output's transform).
    pub(crate) fn tile_region(&self) -> Option<Rectangle<i32, Physical>> {
        match self {
            Self::Cursor(c) if !c.offered() => Some(c.region()),
            _ => None,
        }
    }
}

/// The elements of the windows that could be placed on an output, and why the others
/// could not.
pub(crate) struct SceneElements<R: Renderer> {
    /// Front to back.
    pub(crate) elements: Vec<OutputElement<R>>,
    /// One error per window left out of the frame.
    pub(crate) unplaced: Vec<GeomError>,
}

/// The surface elements (popups included) of the windows on `out` behind the fullscreen
/// ones in front ([`SceneSnapshot::fullscreen`]), front to back, behind the ghosts of the
/// closed windows ([`ghost_elements`]): the origin of each window's surface tree is snapped
/// to the output's pixel grid and passed to `Window::render_elements` at the output scale.
/// A window's decoration comes after (behind) its surfaces: its UI decoration's pieces around
/// its geometry's pixels ([`ui_origin`]).
///
/// A window whose location does not fit the output's physical coordinates is left out of
/// the frame (and reported in `unplaced`); the other windows are still drawn.
pub(crate) fn surface_elements<R>(
    r: &mut R,
    scene: &SceneSnapshot,
    out: &OutputFrame,
    color: &SceneColor,
) -> SceneElements<R>
where
    R: EffectRenderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    let mut placed = ghost_elements(r, scene, out, color);
    let windows = window_elements(
        r,
        scene.windows.get(scene.fullscreen..).unwrap_or(&[]),
        out,
        scene.effects,
        scene.scanout.as_ref(),
        color,
    );
    placed.elements.extend(windows.elements);
    placed.unplaced.extend(windows.unplaced);
    placed
}

/// The elements of the ghosts of `scene` on `out`, front to back: each the snapshot its
/// renderer resolves, stretched over where it is drawn, named in the output's namespace, and
/// behind it its decoration's glasses (judgment-log 139). A ghost whose snapshot the renderer
/// does not have (another generation's) is not drawn; one whose place does not fit the
/// output's physical coordinates is reported in `unplaced`.
pub(crate) fn ghost_elements<R>(
    r: &mut R,
    scene: &SceneSnapshot,
    out: &OutputFrame,
    color: &SceneColor,
) -> SceneElements<R>
where
    R: EffectRenderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    ghosts_on(r, &scene.ghosts, scene.effects, out, color)
}

/// The elements of `ghosts` on `out`, front to back, as [`ghost_elements`] makes them: each
/// adapted to `color`'s target from its snapshot's decodes, its decoration's glasses right
/// behind it, drawn under the map they were made for ([`SceneGhostGlass`]; judgment-log 139).
fn ghosts_on<R>(
    r: &mut R,
    ghosts: &[SceneGhost],
    effects: EffectNamespace,
    out: &OutputFrame,
    color: &SceneColor,
) -> SceneElements<R>
where
    R: EffectRenderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    let mut elements = Vec::new();
    let mut unplaced = Vec::new();
    for ghost in ghosts {
        let Some(texture) = r.snapshot_texture(ghost.key) else {
            continue;
        };
        let geometry = match out.rect_to_physical(ghost.drawn) {
            Ok(geometry) => geometry,
            Err(e) => {
                unplaced.push(e);
                continue;
            }
        };
        if geometry.is_empty() {
            continue;
        }
        let src = Rectangle::from_size(ghost.content.to_f64());
        let adapt = color.adapt_of(&ghost.decodes);
        let clipped = ghost.clip.and_then(|clip| {
            clipped_ghost(
                ghost,
                texture.clone(),
                clip,
                out,
                effects.id(&ghost.id),
                adapt,
            )
        });
        elements.push(match clipped {
            Some(plane) => OutputElement::Picture(plane),
            None => OutputElement::Ghost(
                GhostElement::new(
                    effects.id(&ghost.id),
                    texture,
                    src,
                    rect_to_smithay(geometry),
                    ghost.alpha,
                )
                .adapted(adapt),
            ),
        });
        // Its decoration's glasses behind it, under the map they were made for (J-10227).
        let pieces = ghost
            .glass
            .pieces
            .as_ref()
            .and_then(|p| p.downcast_ref::<Vec<UiPiece<R::TextureId>>>());
        if let (Some(map), Some(pieces)) = (ghost.glass.map, pieces) {
            let under = UiUnder {
                map: &map.map.homography(),
                alpha: map.alpha,
                effects,
            };
            elements.extend(
                ui_elements::<R>(pieces, Some(under))
                    .into_iter()
                    .map(OutputElement::Ui),
            );
        }
    }
    SceneElements { elements, unplaced }
}

/// Ghost `ghost`'s image (`texture`) on `out` through its window's client's corners (`clip`,
/// in the image's px): the plane of the client box mapped where the image is drawn
/// ([`SceneGhost::glass_map`]), at the ghost's alpha, adapted by `adapt`, under `id`; `None`
/// where the image is not drawn.
fn clipped_ghost<R>(
    ghost: &SceneGhost,
    texture: R::TextureId,
    clip: ClientClip,
    out: &OutputFrame,
    id: Id,
    adapt: Option<OutputAdapt>,
) -> Option<PlaneElement<R>>
where
    R: EffectRenderer,
{
    let map = ghost.glass_map(out)?;
    let transform = map.map.homography();
    let rect = rect_from_smithay(clip.rect).ok()?.to_f64();
    let src = Rectangle::new(
        (rect.left(), rect.top()).into(),
        (rect.width(), rect.height()).into(),
    );
    let area = RoundedArea {
        rect,
        radii: clip.radii,
    };
    let tint = [ghost.alpha; 4];
    let commit = commit_of(&(transform, tint, area.rect, adapt.as_ref().map(adapt_key)));
    PlaneElement::new(
        id,
        commit,
        texture,
        src,
        Transform::Normal,
        PlaneEffect {
            area,
            transform,
            tint,
            color: adapt.map_or(TextureColor::BLEND_SPACE, TextureColor::adapted),
        },
    )
}

/// The surface elements of the fullscreen windows in front on `out`
/// ([`SceneSnapshot::fullscreen`]), as [`surface_elements`] makes those of the others.
pub(crate) fn fullscreen_elements<R>(
    r: &mut R,
    scene: &SceneSnapshot,
    out: &OutputFrame,
    color: &SceneColor,
) -> SceneElements<R>
where
    R: EffectRenderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    let front = scene.fullscreen.min(scene.windows.len());
    window_elements(
        r,
        &scene.windows[..front],
        out,
        scene.effects,
        scene.scanout.as_ref(),
        color,
    )
}

/// The surface elements of `windows` on `out`, front to back (see [`surface_elements`]).
///
/// A window as it is (no [`SceneWindow::visual`]) is its plain surfaces, the one of them
/// that is the frame's `scanout` target a candidate for scanout (ADR-027 decision 2,
/// ADR-028 decision 5). A window fx animates is its popups as they are, in front, then its
/// surface tree and decoration as effect elements named in `effects`, mapped from where its
/// frame rests to where it is drawn, at its alpha. Each window's surfaces are drawn in their
/// colors, adapted to `color`'s target as one root ([`RootColor`]).
pub(super) fn window_elements<R>(
    r: &mut R,
    windows: &[SceneWindow],
    out: &OutputFrame,
    effects: EffectNamespace,
    scanout: Option<&ScanoutTarget>,
    color: &SceneColor,
) -> SceneElements<R>
where
    R: EffectRenderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    let mut elements = Vec::new();
    let mut unplaced = Vec::new();
    for w in windows {
        let loc = match w.tree_origin(out) {
            Ok(loc) => loc,
            Err(e) => {
                unplaced.push(e);
                continue;
            }
        };
        let root = color.window(&w.window);
        let placed = match (&w.visual, &w.crossfade) {
            (None, _) => Ok(plain_window_elements(r, w, loc, out, scanout, &root)),
            (Some(visual), Some(crossfade)) => {
                match crossfade_window_elements(r, w, visual, crossfade, loc, out, effects, color) {
                    Some(placed) => placed,
                    None => effect_window_elements(r, w, visual, loc, out, effects, &root),
                }
            }
            (Some(visual), None) => effect_window_elements(r, w, visual, loc, out, effects, &root),
        };
        match placed {
            Ok(placed) => {
                elements.extend(placed.elements);
                unplaced.extend(placed.unplaced);
            }
            Err(e) => unplaced.push(e),
        }
    }
    SceneElements { elements, unplaced }
}

/// The elements of window `w` as it is, its surface tree's origin at `loc`: its popups,
/// its surface tree (the `scanout` target among them a candidate for scanout) and its
/// decoration, its surfaces in their colors (`root`). Under the curve, a window that shows
/// two or more surfaces is its raw layer adapted once, when the scene carries it at the
/// output's scale (CP-M5b-0's D-2; its popups, which the layer shows, are not drawn again);
/// without it, its surfaces are adapted one by one.
fn plain_window_elements<R>(
    r: &mut R,
    w: &SceneWindow,
    loc: SmithayPoint<i32, Physical>,
    out: &OutputFrame,
    scanout: Option<&ScanoutTarget>,
    root: &RootColor,
) -> SceneElements<R>
where
    R: EffectRenderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    let scale = render_scale_to_smithay(out.scale());
    let radii = w.client_radii();
    let popups: Vec<WaylandSurfaceRenderElement<R>> = popup_elements(r, &w.window, loc, scale, 1.0)
        .into_iter()
        .map(|e| e.0)
        .collect();
    let mut tree: Vec<WaylandSurfaceRenderElement<R>> = match w.window.toplevel() {
        Some(toplevel) => render_elements_from_surface_tree(
            r,
            toplevel.wl_surface(),
            loc,
            scale,
            1.0,
            surface_kind(scanout.filter(|_| radii == Radii::SQUARE)),
        ),
        None => w.window.render_elements(r, loc, scale, 1.0),
    };
    let layered = match root.adapt() {
        Some(adapt) if root.stage(popups.len() + tree.len()) == AdaptStage::AfterComposite => {
            let layer = if radii == Radii::SQUARE {
                w.layer.as_ref()
            } else {
                w.decoration
                    .as_ref()
                    .and_then(|d| d.ui.client_composite.as_ref())
            };
            let shown = popups.iter().chain(&tree).map(|e| e.id().clone()).collect();
            layer.and_then(|layer| layer_element(layer, loc, out, adapt, shown))
        }
        _ => None,
    };
    let mut elements: Vec<OutputElement<R>> = match layered {
        Some(layer) => vec![OutputElement::Layer(layer)],
        None if radii != Radii::SQUARE => {
            let mut elements: Vec<_> = popups
                .into_iter()
                .map(|e| colored_element(e, root))
                .collect();
            if let Some(client) = rounded_client_element(
                w,
                loc,
                out.scale(),
                &mut tree,
                root,
                Homography::identity(),
                1.0,
                None,
                None,
            ) {
                elements.push(client);
            } else {
                if let Some(clip) = w.client_geometry(loc, out.scale()) {
                    elements.extend(tree.into_iter().filter_map(|e| {
                        let crop = SurfaceCrop::new(&e, scale, clip)?;
                        let color = root.surface_draw(e.id());
                        let id = color
                            .as_ref()
                            .map_or_else(|| e.id().clone(), |(id, _)| id.clone());
                        Some(OutputElement::Effect(EffectElement {
                            id,
                            surface: SurfaceElement(e),
                            map: EffectMap::IDENTITY,
                            color: color.map(|(_, color)| color),
                            crop: Some(crop),
                        }))
                    }));
                }
            }
            elements
        }
        None => popups
            .into_iter()
            .chain(tree)
            .map(|e| colored_element(e, root))
            .collect(),
    };
    let mut unplaced = Vec::new();
    match window_decoration(w, loc, out, None) {
        Ok(decoration) => elements.extend(decoration),
        Err(e) => unplaced.push(e),
    }
    SceneElements { elements, unplaced }
}

/// Draws a rounded client as one plane, directly from a compatible surface or from its layer.
#[expect(
    clippy::too_many_arguments,
    reason = "the surfaces, placement and shading of a client plane"
)]
fn rounded_client_element<R>(
    w: &SceneWindow,
    loc: SmithayPoint<i32, Physical>,
    scale: Scale120,
    surfaces: &mut Vec<WaylandSurfaceRenderElement<R>>,
    root: &RootColor,
    transform: Homography<OutputPhysical, OutputPhysical>,
    alpha: f32,
    effects: Option<EffectNamespace>,
    shade: Option<UserShade>,
) -> Option<OutputElement<R>>
where
    R: EffectRenderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    let radii = w.client_radii();
    let shaded = |plane: PlaneElement<R>| match shade {
        Some(shade) => plane.with_user(shade),
        None => plane,
    };
    let named = |id: &Id| effects.map_or_else(|| id.clone(), |ns| ns.id(id));
    if let Some(layer) = &w.layer {
        let (client, sampled) = layer.sample_client(w, loc, scale)?;
        let area = RoundedArea {
            rect: rect_from_smithay(client).ok()?.to_f64(),
            radii,
        };
        let adapt = root.adapt();
        let tint = [alpha; 4];
        let effect = PlaneEffect {
            area,
            transform,
            tint,
            color: adapt.map_or(TextureColor::BLEND_SPACE, TextureColor::adapted),
        };
        let commit = commit_of(&(
            layer.revision,
            transform,
            tint,
            area.rect,
            sampled.src,
            adapt.as_ref().map(adapt_key),
        ));
        let plane = PlaneElement::new(
            named(&layer.id),
            commit,
            sampled.texture,
            sampled.src,
            sampled.transform,
            effect,
        )?
        .with_surfaces(surfaces.iter().map(|e| e.id().clone()).collect());
        return Some(OutputElement::Picture(shaded(plane)));
    }
    let [e] = surfaces.as_slice() else {
        return None;
    };
    let smithay_scale = render_scale_to_smithay(scale);
    let geometry = e.geometry(smithay_scale);
    if geometry != w.client_geometry(loc, scale)? {
        return None;
    }
    let color = root.surface_draw(e.id());
    if color.as_ref().is_some_and(|(_, c)| c.ycbcr().is_some()) {
        return None;
    }
    let tint = [e.alpha(); 4];
    let commit = commit_of(&(
        e.current_commit(),
        transform,
        tint,
        e.src(),
        color.as_ref().map(|(id, _)| id),
    ));
    let plane = PlaneElement::of_surface(
        e,
        smithay_scale,
        named(e.id()),
        commit,
        transform,
        tint,
        radii,
    )?;
    let plane = match &color {
        Some((_, color)) => plane.with_color(*color),
        None => plane,
    };
    let mut surface = SurfacePlane::new(shaded(plane), e.buffer().clone());
    if effects.is_some() {
        surface.surface_id = Some(e.id().clone());
    } else {
        let look = commit_of(&(
            radii.0,
            tint,
            e.src(),
            e.transform() as u8,
            color.as_ref().map(|(_, color)| color),
            (geometry.size.w, geometry.size.h),
            (e.buffer_size().w, e.buffer_size().h),
        ));
        let e = surfaces.pop().expect("one direct surface");
        surface.plane = surface
            .plane
            .with_commit(commit_of(&(look, e.current_commit())));
        surface.direct = Some(Box::new(DirectSurface { element: e, look }));
    }
    Some(OutputElement::Plane(surface))
}

/// The element of surface `e` of `root`: Smithay's plain element if it is drawn as it is,
/// else a [`ColorSurfaceElement`] under its color's id.
fn colored_element<R>(e: WaylandSurfaceRenderElement<R>, root: &RootColor) -> OutputElement<R>
where
    R: EffectRenderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    match root.surface_draw(e.id()) {
        Some((id, color)) => OutputElement::ColorSurface(ColorSurfaceElement::new(e, id, color)),
        None => OutputElement::Surface(SurfaceElement(e)),
    }
}

/// The raw layer of window `w` (its surface tree's origin at `loc`) on `out`, adapted by
/// `adapt`: `None` if the scene carries no layer of it at the output's scale, or one of
/// another renderer.
fn layer_element<T: Clone + 'static>(
    layer: &SceneWindowLayer,
    loc: SmithayPoint<i32, Physical>,
    out: &OutputFrame,
    adapt: OutputAdapt,
    shown: Vec<Id>,
) -> Option<LayerElement<T>> {
    if layer.scale != out.scale() {
        return None;
    }
    let texture = layer.texture.downcast_ref::<T>()?;
    let place = Rectangle::new(loc + layer.rect.loc, layer.rect.size);
    let commit = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (layer.revision, adapt_key(&adapt)).hash(&mut hasher);
        CommitCounter::from(hasher.finish() as usize)
    };
    Some(LayerElement::new(
        adapted_id(&layer.id, Some(adapt)),
        commit,
        texture.clone(),
        Rectangle::from_size((f64::from(layer.rect.size.w), f64::from(layer.rect.size.h)).into()),
        place,
        adapt,
        shown,
    ))
}

/// The elements of window `w` as fx draws it (`visual`), its surface tree's origin at `loc`
/// at rest: its popups as they are, in front (never transformed: ADR-027 decision 2), then
/// each surface of its tree on a plane mapped from where its frame rests to where it is drawn
/// (scaled about its middle, with fractional coordinates), at its alpha (each surface's own:
/// a subsurface over another shows through it, ADR-027's known difference), and its
/// decoration and shadow mapped likewise. Nothing but the popups at alpha 0.
///
/// A surface of a single color (a single-pixel buffer: no texture to put on a plane) is
/// Smithay's element scaled in whole pixels, or a projected fill while tilted.
/// A window on a mesh (wobbling, squeezing) is drawn by [`mesh_window_elements`].
///
/// Each surface's plane draws it in its color (`root`): its decode and the window's
/// adaptation. Under the curve, a window that shows two or more surfaces and no popup is its
/// raw layer on one plane, adapted once, when the scene carries it (CP-M5b-0's D-2). A popup
/// stays as it is, in front (the layer, which shows it under the window's map and alpha, is
/// not drawn then: J-2929); the surfaces are then curved one by one.
fn effect_window_elements<R>(
    r: &mut R,
    w: &SceneWindow,
    visual: &VisualState,
    loc: SmithayPoint<i32, Physical>,
    out: &OutputFrame,
    effects: EffectNamespace,
    root: &RootColor,
) -> Result<SceneElements<R>, GeomError>
where
    R: EffectRenderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    if visual.mesh.is_some() || visual.squeeze.is_some() {
        return mesh_window_elements(r, w, visual, loc, out, effects, root);
    }
    let scale = render_scale_to_smithay(out.scale());
    let fallback = if visual.tilt.is_flat() {
        Some(EffectMap::new(
            out.rect_to_physical(visual.rest)?,
            out.rect_to_physical(visual.drawn)?,
        ))
    } else {
        None
    };
    let map = plane_map(out, visual);
    let popups = popup_elements(r, &w.window, loc, scale, visual.in_place as f32);
    let alpha = visual.alpha as f32;
    let radii = w.client_radii();
    let mut surfaces = match (w.window.toplevel(), alpha > 0.0) {
        (Some(toplevel), true) => {
            render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<R>>(
                r,
                toplevel.wl_surface(),
                loc,
                scale,
                alpha,
                Kind::Unspecified,
            )
        }
        _ => Vec::new(),
    };
    let layered = match root.adapt() {
        Some(adapt)
            if radii == Radii::SQUARE
                && visual.tilt.is_flat()
                && alpha > 0.0
                && popups.is_empty()
                && root.stage(surfaces.len()) == AdaptStage::AfterComposite =>
        {
            layer_plane(w, loc, out, &map, alpha, adapt, effects)
        }
        _ => None,
    };
    let shade = user_shade(visual, out, koke_render::UserVertex::Plane);
    let shaded = |plane: PlaneElement<R>| match shade {
        Some(shade) => plane.with_user(shade),
        None => plane,
    };
    let whole = layered.is_some();
    let mut elements: Vec<OutputElement<R>> = match layered {
        Some(plane) => vec![OutputElement::Picture(shaded(plane))],
        None => popups
            .into_iter()
            .map(|e| colored_element(e.0, root))
            .collect(),
    };
    if alpha <= 0.0 {
        return Ok(SceneElements {
            elements,
            unplaced: Vec::new(),
        });
    }
    let rounded = (radii != Radii::SQUARE || (!visual.tilt.is_flat() && w.layer.is_some()))
        .then(|| {
            rounded_client_element(
                w,
                loc,
                out.scale(),
                &mut surfaces,
                root,
                map,
                alpha,
                Some(effects),
                shade,
            )
        })
        .flatten();
    let whole = whole || rounded.is_some();
    elements.extend(rounded);
    let clip = w.client_geometry(loc, out.scale());
    // The layer shows the surfaces when it is drawn.
    for e in surfaces.into_iter().filter(|_| !whole) {
        let crop = if radii == Radii::SQUARE {
            None
        } else {
            let Some(crop) = clip.and_then(|clip| SurfaceCrop::new(&e, scale, clip)) else {
                continue;
            };
            Some(crop)
        };
        let color = root.surface_draw(e.id());
        // A YCbCr buffer shows only through its decode, which a plane does not sample: the
        // surface can only fall back to a flat draw when the window is flat.
        if let Some((color_id, color)) = color.as_ref().filter(|(_, c)| c.ycbcr().is_some()) {
            if let Some(map) = fallback {
                elements.push(OutputElement::Effect(EffectElement {
                    id: effects.id(color_id),
                    surface: SurfaceElement(e),
                    map,
                    color: Some(*color),
                    crop,
                }));
            }
            continue;
        }
        let id = effects.id(e.id());
        if !visual.tilt.is_flat()
            && let WaylandSurfaceTexture::SolidColor(fill) = e.texture()
        {
            let rect = match crop {
                Some(crop) => crop.place,
                None => rect_from_smithay(e.geometry(scale))?,
            };
            let area = RoundedArea {
                rect: rect.to_f64(),
                radii: Radii::SQUARE,
            };
            let shape = SdfShape::Fill {
                area,
                color: *fill * e.alpha(),
            };
            let place = ShapePlace { map, clip: None };
            let commit = commit_of(&(0u8, e.current_commit(), &shape, &place));
            if map.project(area.rect).is_ok()
                && let Some(fill) = ShapeElement::projected(id, commit, shape, place)
            {
                elements.push(OutputElement::Shape(fill));
            }
            continue;
        }
        // fx's alpha times the surface's wp_alpha_modifier_v1 multiplier (F3-4): the element
        // was made at fx's alpha.
        let commit = plane_commit(
            e.current_commit(),
            &map,
            e.alpha(),
            color.as_ref().map(|(id, _)| id),
        );
        let tint = [e.alpha(); 4];
        let plane = match crop {
            Some(crop) => PlaneElement::of_surface_within(
                &e,
                scale,
                id.clone(),
                commit_of(&(commit, crop.src, crop.place)),
                map,
                tint,
                crop.place.to_f64(),
            ),
            None => {
                PlaneElement::of_surface(&e, scale, id.clone(), commit, map, tint, Radii::SQUARE)
            }
        };
        match (plane, fallback) {
            (Some(plane), _) => elements.push(OutputElement::Plane(SurfacePlane {
                plane: shaded(match color {
                    Some((_, color)) => plane.with_color(color),
                    None => plane,
                }),
                buffer: e.buffer().clone(),
                surface_id: None,
                direct: None,
            })),
            (None, Some(map)) => elements.push(OutputElement::Effect(EffectElement {
                id,
                surface: SurfaceElement(e),
                map,
                color: None,
                crop,
            })),
            (None, None) => {}
        }
    }
    let mut unplaced = Vec::new();
    let under = UiUnder {
        map: &map,
        alpha,
        effects,
    };
    match window_decoration(w, loc, out, Some(under)) {
        Ok(decoration) => elements.extend(decoration),
        Err(e) => unplaced.push(e),
    }
    Ok(SceneElements { elements, unplaced })
}

/// The elements of window `w` as fx draws it on a mesh (`visual`: wobbling, or squeezing into
/// a target), its surface tree's origin at `loc` at rest: its popups as they are, in front,
/// then its surfaces stretched over their parts of the mesh of its frame, at its alpha, and
/// its decoration mapped onto the box of the mesh's corners (ADR-027's known difference: a
/// decoration is not bent). A window of several surfaces (or with popups) is one image on the
/// mesh, its raw layer, when the scene carries it at the output's scale (no seams between the
/// surfaces, no subsurface showing through another; its popups, which the layer shows, are
/// bent with it); without it (the frame before its layer is drawn) each surface is bent on
/// its own part. Squeezing wins over wobbling. A surface of a single
/// color is Smithay's element mapped onto the box of the corners instead.
///
/// A mesh adapts and does not decode: the layer of a window with a color-managed surface
/// (which the runtime attaches) is adapted by the window's adaptation (`root`); without it,
/// a surface that needs its decode is moved and scaled with the window unbent, in its color,
/// as a surface of a single color is (told once; K1-5).
fn mesh_window_elements<R>(
    r: &mut R,
    w: &SceneWindow,
    visual: &VisualState,
    loc: SmithayPoint<i32, Physical>,
    out: &OutputFrame,
    effects: EffectNamespace,
    root: &RootColor,
) -> Result<SceneElements<R>, GeomError>
where
    R: EffectRenderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    let scale = render_scale_to_smithay(out.scale());
    let popups: Vec<OutputElement<R>> =
        popup_elements(r, &w.window, loc, scale, visual.in_place as f32)
            .into_iter()
            .map(|e| colored_element(e.0, root))
            .collect();
    let mut elements = Vec::new();
    let alpha = visual.alpha as f32;
    let frame = mesh_frame(w, visual, loc, out)?;
    let map = effect_map(out, visual);
    let (Some(shape), true) = (mesh_shape(visual, frame, &map), alpha > 0.0) else {
        return Ok(SceneElements {
            elements: popups,
            unplaced: Vec::new(),
        });
    };
    let adapt = root.adapt();
    let radii = w.client_radii();
    let shade = user_shade(visual, out, koke_render::UserVertex::Mesh);
    let shaded = |mesh: MeshElement<R>| match shade {
        Some(shade) => mesh.with_user(shade),
        None => mesh,
    };
    if adapt.is_none()
        && let Some(bent) = bent_mesh(
            w,
            loc,
            out,
            frame,
            |part, size| MeshEffect {
                shape,
                map,
                part,
                size,
                radii: Radii::SQUARE,
                tint: [alpha; 4],
                adapt: None,
            },
            effects,
        )?
    {
        // The layer shows the popups, the surfaces and the decoration: nothing else is drawn
        // but the decoration's glasses under it, on the same mesh (none under a user's shader).
        let glasses = bent_glasses(w, bent.mesh.effect(), out, effects);
        let bent = WindowMesh {
            mesh: shaded(bent.mesh),
            ..bent
        };
        return Ok(SceneElements {
            elements: popups
                .into_iter()
                .filter(|_| radii != Radii::SQUARE)
                .chain(std::iter::once(OutputElement::Mesh(bent)))
                .chain(glasses)
                .collect(),
            unplaced: Vec::new(),
        });
    }
    let mut layered = false;
    let effect = |part: MeshPart, size: Rectangle<i32, Physical>| MeshEffect {
        shape,
        map,
        part,
        size: Size::new(f64::from(size.size.w), f64::from(size.size.h)).unwrap_or(frame.size()),
        radii: Radii::SQUARE,
        tint: [alpha; 4],
        adapt,
    };
    let corners = corner_box(&effect(
        MeshPart::WHOLE,
        rect_to_smithay(frame.round_out()?),
    ));
    let boxed = box_map(frame, corners).then(&map);
    // A surface of a single color is moved and scaled with the window but not turned, as
    // `effect_window_elements` draws it.
    let single = || -> Result<EffectMap, GeomError> {
        let straight = effect_map(
            out,
            &VisualState {
                rotation: 0.0,
                ..visual.clone()
            },
        );
        let (a, b) = (
            straight.map(corners.origin()),
            straight.map(Point::new(corners.right(), corners.bottom())),
        );
        Ok(EffectMap::new(
            frame.round_out()?,
            Rect::from_edges(a.x(), a.y(), b.x(), b.y())?.round_out()?,
        ))
    };
    if let Some(toplevel) = w.window.toplevel() {
        let surfaces = render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<R>>(
            r,
            toplevel.wl_surface(),
            loc,
            scale,
            1.0,
            Kind::Unspecified,
        );
        let layer = w
            .layer
            .as_ref()
            .filter(|layer| layer.scale == out.scale())
            .and_then(|layer| {
                let (place, sampled) = if radii == Radii::SQUARE {
                    (
                        Rectangle::new(loc + layer.rect.loc, layer.rect.size),
                        Sampled {
                            texture: layer.texture.downcast_ref::<R::TextureId>()?.clone(),
                            src: Rectangle::from_size(
                                (f64::from(layer.rect.size.w), f64::from(layer.rect.size.h)).into(),
                            ),
                            transform: Transform::Normal,
                        },
                    )
                } else {
                    layer.sample_client(w, loc, out.scale())?
                };
                Some((layer, place, sampled))
            });
        match layer {
            Some((layer, place, sampled)) => {
                let part = MeshPart::of(rect_from_smithay(place)?.to_f64(), frame);
                let mesh = part.and_then(|part| {
                    let effect = MeshEffect {
                        radii,
                        ..effect(part, place)
                    };
                    let commit = if radii == Radii::SQUARE {
                        mesh_commit(layer.revision, &effect)
                    } else {
                        mesh_commit((layer.revision, sampled.src), &effect)
                    };
                    MeshElement::new(effects.id(&layer.id), commit, sampled, effect).map(shaded)
                });
                if let Some(mesh) = mesh {
                    elements.push(OutputElement::Mesh(WindowMesh { mesh, buffer: None }));
                    layered = true;
                }
            }
            None => {
                let clip = w.client_geometry(loc, out.scale());
                for e in surfaces {
                    let crop = if radii == Radii::SQUARE {
                        None
                    } else {
                        let Some(crop) = clip.and_then(|clip| SurfaceCrop::new(&e, scale, clip))
                        else {
                            continue;
                        };
                        Some(crop)
                    };
                    let id = effects.id(e.id());
                    let color = root.surface_draw(e.id());
                    // A surface that needs its decode (a color-managed one; a YCbCr buffer
                    // shows only through it) is not bent, as a mesh does not decode: it is
                    // moved and scaled as a surface, in its color (K1-5).
                    let decoded = color
                        .as_ref()
                        .filter(|(_, c)| c.decode.is_some())
                        .map(|(color_id, c)| (effects.id(color_id), *c));
                    if decoded.is_some() {
                        static UNBENT: Once = Once::new();
                        UNBENT.call_once(|| {
                            tracing::warn!(
                                "a color-managed surface is bent without its window's layer: \
                                 moved and scaled unbent, in its color (told once)"
                            );
                        });
                    }
                    let place =
                        crop.map_or_else(|| e.geometry(scale), |crop| rect_to_smithay(crop.place));
                    let part = MeshPart::of(rect_from_smithay(place)?.to_f64(), frame);
                    let mesh = match (e.texture(), part) {
                        _ if decoded.is_some() => None,
                        (WaylandSurfaceTexture::Texture(texture), Some(part)) => {
                            let client = radii != Radii::SQUARE && clip == Some(place);
                            // The element was made at an alpha of 1: its own is the surface's
                            // wp_alpha_modifier_v1 multiplier (F3-4).
                            let effect = MeshEffect {
                                radii: if client { radii } else { Radii::SQUARE },
                                tint: [alpha * e.alpha(); 4],
                                ..effect(part, place)
                            };
                            let sampled = Sampled {
                                texture: texture.clone(),
                                src: crop.map_or_else(|| e.src(), |crop| crop.src),
                                transform: e.transform(),
                            };
                            let commit = (e.current_commit(), color.as_ref().map(|(id, _)| id));
                            let commit = match crop {
                                Some(_) => mesh_commit((commit, sampled.src), &effect),
                                None => mesh_commit(commit, &effect),
                            };
                            MeshElement::new(id.clone(), commit, sampled, effect).map(shaded)
                        }
                        _ => None,
                    };
                    match mesh {
                        Some(mesh) => elements.push(OutputElement::Mesh(WindowMesh {
                            mesh,
                            buffer: Some(e.buffer().clone()),
                        })),
                        None => {
                            let (id, color) = match decoded {
                                Some((id, color)) => (id, Some(color)),
                                None => (id, None),
                            };
                            elements.push(OutputElement::Effect(EffectElement {
                                id,
                                surface: SurfaceElement(e),
                                map: single()?,
                                color,
                                crop,
                            }))
                        }
                    }
                }
            }
        }
    }
    let mut unplaced = Vec::new();
    let under = UiUnder {
        map: &boxed.homography(),
        alpha,
        effects,
    };
    match window_decoration(w, loc, out, Some(under)) {
        Ok(decoration) => elements.extend(decoration),
        Err(e) => unplaced.push(e),
    }
    // The layer shows the popups too, bent with the window: they are not drawn again.
    let elements = if layered && radii == Radii::SQUARE {
        elements
    } else {
        popups.into_iter().chain(elements).collect()
    };
    Ok(SceneElements { elements, unplaced })
}

/// The mesh of window `w`'s bent layer (m6-plan U9: its surfaces and its UI decoration as
/// one image, the decoration bent with the window), its surface tree's origin at `loc` on
/// `out` and its frame at rest `frame`, drawn by `effect` of its part of the frame and its
/// size: `None` if the scene carries no such layer at the output's scale, or one of another
/// renderer.
fn bent_mesh<R>(
    w: &SceneWindow,
    loc: SmithayPoint<i32, Physical>,
    out: &OutputFrame,
    frame: Rect<f64, OutputPhysical>,
    effect: impl Fn(MeshPart, Size<f64, OutputPhysical>) -> MeshEffect,
    effects: EffectNamespace,
) -> Result<Option<WindowMesh<R>>, GeomError>
where
    R: EffectRenderer,
    R::TextureId: Clone + 'static,
{
    let Some(layer) = w
        .decoration
        .as_ref()
        .map(|d| &d.ui)
        .and_then(|ui| ui.bent.as_ref())
        .filter(|layer| layer.scale == out.scale())
    else {
        return Ok(None);
    };
    let Some(texture) = layer.texture.downcast_ref::<R::TextureId>() else {
        return Ok(None);
    };
    let place = Rectangle::new(loc + layer.rect.loc, layer.rect.size);
    let Some(part) = MeshPart::of(rect_from_smithay(place)?.to_f64(), frame) else {
        return Ok(None);
    };
    let size = Size::new(f64::from(place.size.w), f64::from(place.size.h)).unwrap_or(frame.size());
    let effect = effect(part, size);
    let sampled = Sampled {
        texture: texture.clone(),
        src: Rectangle::from_size(
            (f64::from(layer.rect.size.w), f64::from(layer.rect.size.h)).into(),
        ),
        transform: Transform::Normal,
    };
    let commit = mesh_commit(layer.revision, &effect);
    Ok(
        MeshElement::new(effects.id(&layer.id), commit, sampled, effect)
            .map(|mesh| WindowMesh { mesh, buffer: None }),
    )
}

/// The glasses of window `w`'s decoration bent with it in its bent layer (the user's request
/// of 2026-11-16), each on the mesh `effect` that draws the bent layer (its masks are of the
/// bent layer's rectangle), front to back: none of another renderer's, and none while a
/// user's shader draws the mesh ([`SceneWindow::glass_under_mesh`]).
fn bent_glasses<R>(
    w: &SceneWindow,
    effect: &MeshEffect,
    out: &OutputFrame,
    effects: EffectNamespace,
) -> Vec<OutputElement<R>>
where
    R: EffectRenderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    let Some(ui) = w
        .decoration
        .as_ref()
        .map(|d| &d.ui)
        .filter(|_| w.glass_under_mesh())
    else {
        return Vec::new();
    };
    let size = out.physical_size();
    let output = Rectangle::from_size((size.w(), size.h()).into());
    ui.bent_glasses
        .iter()
        .filter(|glass| glass.mask.scale == out.scale())
        .filter_map(|glass| {
            let texture = glass.mask.texture.downcast_ref::<R::TextureId>()?;
            let rect = glass.mask.rect;
            let mask = Sampled {
                texture: texture.clone(),
                src: Rectangle::from_size((f64::from(rect.size.w), f64::from(rect.size.h)).into()),
                transform: Transform::Normal,
            };
            let commit = commit_of(&(glass.commit, glass.mask.revision));
            let element = crate::elements::ui::aero::BentGlassElement::new(
                effects.id(&glass.mask.id),
                commit,
                mask,
                *effect,
                glass.blur,
                output,
            )?;
            let ui: crate::elements::ui::UiElement<R> =
                crate::elements::ui::aero::AeroElement::BentGlass(Box::new(element)).into();
            Some(OutputElement::Ui(ui))
        })
        .collect()
}

/// Where window `w`'s frame (`visual.rest`: its geometry and the decoration kokeWM draws
/// around it) lies on `out` in physical pixels, its surface tree's origin at `loc`: its
/// geometry placed as a capture of the window places it (`layer_geometry`), grown by the
/// decoration's insets. A mesh at rest covers exactly this.
fn mesh_frame(
    w: &SceneWindow,
    visual: &VisualState,
    loc: SmithayPoint<i32, Physical>,
    out: &OutputFrame,
) -> Result<Rect<f64, OutputPhysical>, GeomError> {
    let geometry = if w.client_radii() == Radii::SQUARE {
        let inner = layer_geometry(w.window.geometry(), out.scale());
        Rectangle::new(loc + inner.loc, inner.size)
    } else {
        super::layer::client_geometry(&w.window, loc, out.scale())?
    };
    let client = rect_from_smithay(geometry)?.to_f64();
    let k = out.scale().as_f64();
    let size = w.window.geometry().size;
    let rest = visual.rest;
    let (left, top) = (w.loc.x() - rest.left(), w.loc.y() - rest.top());
    let right = rest.right() - (w.loc.x() + f64::from(size.w));
    let bottom = rest.bottom() - (w.loc.y() + f64::from(size.h));
    Rect::from_edges(
        client.left() - left * k,
        client.top() - top * k,
        client.right() + right * k,
        client.bottom() + bottom * k,
    )
}

/// The mesh of a window's `frame` (in the output's physical space, where its frame rests at
/// `visual.rest`) as fx draws it where its frame rests, to be drawn under `map` (its
/// placement: [`effect_map`]): squeezed into its target, or the wobbly patch; each point
/// placed relative to the frame as its logical point is relative to the rest, so that a mesh
/// at rest is exactly the frame. The target of a squeeze is where it is on the output: the
/// squeeze goes into the place `map` takes there (a point exactly; a rectangle's box, under a
/// turn). `None` without either.
fn mesh_shape(
    visual: &VisualState,
    frame: Rect<f64, OutputPhysical>,
    map: &Affine2<OutputPhysical>,
) -> Option<MeshShape> {
    let rest = visual.rest;
    let ratio = |to: f64, from: f64| if from > 0.0 { to / from } else { 1.0 };
    let (kx, ky) = (
        ratio(frame.width(), rest.width()),
        ratio(frame.height(), rest.height()),
    );
    let point = |p: Point<f64, GlobalLogical>| {
        Point::<f64, OutputPhysical>::new(
            frame.left() + (p.x() - rest.left()) * kx,
            frame.top() + (p.y() - rest.top()) * ky,
        )
    };
    if let Some(Squeeze { into, t }) = visual.squeeze {
        let unplaced = map.inverse().unwrap_or(Affine2::identity());
        let corners = [
            Point::new(into.left(), into.top()),
            Point::new(into.right(), into.top()),
            Point::new(into.left(), into.bottom()),
            Point::new(into.right(), into.bottom()),
        ]
        .map(|p| unplaced.map(point(p)));
        let (mut l, mut t0, mut r, mut b) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for p in corners {
            (l, t0, r, b) = (l.min(p.x()), t0.min(p.y()), r.max(p.x()), b.max(p.y()));
        }
        let to = Rect::from_edges(l, t0, r, b).ok()?;
        return Some(MeshShape::Squeeze { from: frame, to, t });
    }
    let mesh = visual.mesh.as_ref()?;
    Some(MeshShape::Bezier(mesh.points().map(point)))
}

/// The box of the corners of `effect`'s surface where it lies (before its map): where a
/// window's decoration goes while its surfaces are bent, before the window's placement.
fn corner_box(effect: &MeshEffect) -> Rect<f64, OutputPhysical> {
    let surface = MeshEffect {
        map: Affine2::identity(),
        adapt: None,
        ..*effect
    }
    .surface();
    let corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)].map(|(u, v)| {
        let p = surface.point(u, v);
        (p.x(), p.y())
    });
    let (mut l, mut t, mut r, mut b) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for (x, y) in corners {
        (l, t, r, b) = (l.min(x), t.min(y), r.max(x), b.max(y));
    }
    Rect::from_edges(l, t, r, b)
        .unwrap_or(Rect::from_size(Size::new(0.0, 0.0).expect("an empty size")))
}

/// The map of `from` onto `to` (scaling about `from`'s corner, then moving it to `to`'s).
fn box_map(
    from: Rect<f64, OutputPhysical>,
    to: Rect<f64, OutputPhysical>,
) -> Affine2<OutputPhysical> {
    let ratio = |to: f64, from: f64| if from > 0.0 { to / from } else { 1.0 };
    Affine2::translation(-from.left(), -from.top())
        .then(&Affine2::scaling(
            ratio(to.width(), from.width()),
            ratio(to.height(), from.height()),
        ))
        .then(&Affine2::translation(to.left(), to.top()))
}

/// A mesh's commit: it changes with what it samples (`content`: a surface's commit and the id
/// of its color, or a layer's revision) and with its surface and tint.
fn mesh_commit(content: impl DrawnBits, effect: &MeshEffect) -> CommitCounter {
    commit_of(&(content, effect))
}

/// The elements of window `w` in grid's crossfade (`crossfade`), as fx draws it (`visual`),
/// its surface tree's origin at `loc` at rest: its popups as they are, in front, then its old
/// contents (the snapshot's part its old geometry covered) fading into its new ones (its raw
/// layer's part its geometry covers) on one plane, its geometry mapped from where its frame
/// rests to where it is drawn, at its alpha (the renderer's crossfade: at t = 1 nothing of
/// the old shows, a translucent window too); then its decoration mapped likewise. `None` if
/// the renderer resolves either image no more (another generation's), or the window has no
/// layer for the frame: the caller draws it moving as it is.
///
/// Both images are decoded: their mix is adapted once to `color`'s target, from the headroom
/// of the old snapshot's surfaces and the window's now together (CP-M5b-0's D-3).
#[expect(
    clippy::too_many_arguments,
    reason = "the window, its look, its crossfade, where, and the frame's namespace and color"
)]
fn crossfade_window_elements<R>(
    r: &mut R,
    w: &SceneWindow,
    visual: &VisualState,
    crossfade: &SceneCrossfade,
    loc: SmithayPoint<i32, Physical>,
    out: &OutputFrame,
    effects: EffectNamespace,
    color: &SceneColor,
) -> Option<Result<SceneElements<R>, GeomError>>
where
    R: EffectRenderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    let new = crossfade.new.as_ref()?;
    let old_texture = r.snapshot_texture(crossfade.old.key)?;
    let new_texture = r.snapshot_texture(new.key)?;
    let scale = render_scale_to_smithay(out.scale());
    let root = color.window(&w.window);
    let adapt = color.adapt_of(
        crossfade
            .old
            .decodes
            .iter()
            .chain(&new.decodes)
            .chain(root.decodes()),
    );
    let mut elements: Vec<OutputElement<R>> =
        popup_elements(r, &w.window, loc, scale, visual.in_place as f32)
            .into_iter()
            .map(|e| colored_element(e.0, &root))
            .collect();
    let map = plane_map(out, visual);
    let alpha = visual.alpha as f32;
    let k = out.scale().as_f64();
    let origin = out.origin();
    let size = w.window.geometry().size;
    let geometry = Rect::<f64, OutputPhysical>::new(
        Point::new(
            (w.loc.x() - f64::from(origin.x())) * k,
            (w.loc.y() - f64::from(origin.y())) * k,
        ),
        match Size::new(f64::from(size.w) * k, f64::from(size.h) * k) {
            Ok(size) => size,
            Err(e) => return Some(Err(e)),
        },
    );
    let geometry = if w.client_radii() == Radii::SQUARE {
        geometry
    } else {
        super::layer::client_geometry(&w.window, loc, out.scale())
            .and_then(rect_from_smithay)
            .map(|rect| rect.to_f64())
    };
    let geometry = match geometry {
        Ok(geometry) => geometry,
        Err(e) => return Some(Err(e)),
    };
    let t = crossfade.t.clamp(0.0, 1.0) as f32;
    let commit = crossfade_commit(t, &map, alpha, new.revision, adapt.as_ref());
    let sampled = |texture, src| Sampled {
        texture,
        src,
        transform: Transform::Normal,
    };
    let effect = PlaneEffect {
        area: RoundedArea {
            rect: geometry,
            radii: w.client_radii(),
        },
        transform: map,
        tint: [alpha; 4],
        color: TextureColor {
            decode: None,
            adapt,
        },
    };
    if alpha > 0.0
        && let Some(plane) = PlaneElement::crossfade(
            effects.id(&crossfade.id),
            commit,
            sampled(old_texture, crossfade.old.src),
            sampled(new_texture, new.src),
            t,
            effect,
        )
    {
        // Old contents as they are (their mask refused) go to no user's shader that reads
        // them: it might not round them (W8-R3#6).
        let shade = user_shade(visual, out, koke_render::UserVertex::Plane)
            .filter(|shade| crossfade.old_clip.is_none() || shade.second != UserBinding::Old);
        let plane = match shade {
            Some(shade) => plane.with_user(shade),
            None => plane,
        };
        elements.push(OutputElement::Picture(plane));
    }
    let mut unplaced = Vec::new();
    let under = UiUnder {
        map: &map,
        alpha,
        effects,
    };
    match window_decoration(w, loc, out, Some(under)) {
        Ok(decoration) => elements.extend(decoration),
        Err(e) => unplaced.push(e),
    }
    Some(Ok(SceneElements { elements, unplaced }))
}

/// Where fx draws a window on `out` (`visual`), in the output's physical space: its
/// [`VisualState::placement`] (its frame's rest scaled about its middle, moved to where it is
/// drawn, and turned about the middle there).
fn effect_map(out: &OutputFrame, visual: &VisualState) -> Affine2<OutputPhysical> {
    let (to_logical, to_physical) = effect_coordinates(out);
    let map = to_logical.then(&visual.placement()).then(&to_physical);
    Affine2::from_rows(map.rows())
}

/// The window's plane, including its tilt, in the output's physical pixels.
fn plane_map(
    out: &OutputFrame,
    visual: &VisualState,
) -> Homography<OutputPhysical, OutputPhysical> {
    if visual.tilt.is_flat() {
        return effect_map(out, visual).homography();
    }
    let (to_logical, to_physical) = effect_coordinates(out);
    to_logical
        .homography()
        .then(&visual.projection())
        .then(&to_physical.homography())
        .relabel()
}

fn effect_coordinates(out: &OutputFrame) -> (Affine2<GlobalLogical>, Affine2<GlobalLogical>) {
    let k = out.scale().as_f64();
    let origin = out.origin();
    let (x, y) = (f64::from(origin.x()), f64::from(origin.y()));
    let to_logical =
        Affine2::<GlobalLogical>::scaling(1.0 / k, 1.0 / k).then(&Affine2::translation(x, y));
    let to_physical = Affine2::translation(-x, -y).then(&Affine2::scaling(k, k));
    (to_logical, to_physical)
}

/// Whether a user's shader draws the window of `visual` on a surface of `vertex`'s kind this
/// frame: the shader the app resolved for the frame is of that kind (m7-plan 4.7), as
/// [`user_shade`] gives one.
fn shader_draws(visual: &VisualState, vertex: koke_render::UserVertex) -> bool {
    visual
        .shader
        .as_ref()
        .and_then(|look| look.drawn)
        .is_some_and(|drawn| drawn.pipeline.vertex == vertex)
}

/// The shade of the user's shader the effect draws window `w` with on `out` (`visual`'s, as
/// the app resolved it: m7-plan 4.7), if it draws one on a surface of `vertex`'s: a shader of
/// the other vertex stage than the effect draws on (a plane's on a mesh, or the other way)
/// draws the effect's look without the shader, told once (J-7228; A11 (b): the draw path
/// decides it, frame by frame). Its size is the window's frame at rest, physical then logical
/// (ABI v1's `koke_size`).
fn user_shade(
    visual: &VisualState,
    out: &OutputFrame,
    vertex: koke_render::UserVertex,
) -> Option<UserShade> {
    let look = visual.shader.as_ref()?;
    let drawn = look.drawn?;
    if drawn.pipeline.vertex != vertex {
        static OTHER_KIND: Once = Once::new();
        OTHER_KIND.call_once(|| {
            tracing::warn!(
                ?vertex,
                "a declared effect draws its window on another surface than its shader's kind \
                 is for: it draws without the shader (told once)"
            );
        });
        return None;
    }
    let k = out.scale().as_f64();
    let rest = visual.rest;
    let (w, h) = (rest.width(), rest.height());
    Some(UserShade {
        pipeline: drawn.pipeline,
        time: look.time,
        scale: k as f32,
        size: [(w * k) as f32, (h * k) as f32, w as f32, h as f32],
        values: drawn.values,
        second: match look.second {
            None => UserBinding::Clear,
            Some(ShaderSecond::Old) => UserBinding::Old,
            Some(ShaderSecond::Backdrop) => UserBinding::Backdrop,
        },
    })
}

/// A crossfade's plane's commit: it changes with how far it faded (`t`), its map, its alpha,
/// the new image's revision and the adaptation of their mix.
fn crossfade_commit(
    t: f32,
    map: &Homography<OutputPhysical, OutputPhysical>,
    alpha: f32,
    revision: u64,
    adapt: Option<&OutputAdapt>,
) -> CommitCounter {
    commit_of(&(t, map, alpha, revision, adapt.map(adapt_key)))
}

/// A plane's commit: it changes with its surface's commit, its map, its alpha and the id
/// of the color it is drawn in (another color draws it whole).
fn plane_commit(
    surface: CommitCounter,
    map: &Homography<OutputPhysical, OutputPhysical>,
    alpha: f32,
    color: Option<&Id>,
) -> CommitCounter {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    // A single-pixel fill under this same id starts with tag 0.
    (1u8, surface, map, alpha).feed(&mut hasher);
    // The color's id by its `Hash`, as before the commits took bits (judgment-log 146.1:
    // its allocation's address, which a later id may take; 付録 A).
    color.hash(&mut hasher);
    CommitCounter::from(hasher.finish() as usize)
}

/// A layer's plane's commit: it changes with the layer's revision, its map, its alpha and
/// its adaptation.
fn layer_plane_commit(
    revision: u64,
    map: &Homography<OutputPhysical, OutputPhysical>,
    alpha: f32,
    adapt: &OutputAdapt,
) -> CommitCounter {
    commit_of(&(revision, map, alpha, adapt_key(adapt)))
}

/// The raw layer of window `w` (its surface tree's origin at `loc` at rest) on one plane
/// mapped by `map` at `alpha`, adapted by `adapt` (D-2), named in `effects`: `None` if the
/// scene carries no layer of it at the output's scale, or one of another renderer.
fn layer_plane<R>(
    w: &SceneWindow,
    loc: SmithayPoint<i32, Physical>,
    out: &OutputFrame,
    map: &Homography<OutputPhysical, OutputPhysical>,
    alpha: f32,
    adapt: OutputAdapt,
    effects: EffectNamespace,
) -> Option<PlaneElement<R>>
where
    R: EffectRenderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    let layer = w
        .layer
        .as_ref()
        .filter(|layer| layer.scale == out.scale())?;
    let texture = layer.texture.downcast_ref::<R::TextureId>()?;
    let place = rect_from_smithay(Rectangle::new(loc + layer.rect.loc, layer.rect.size)).ok()?;
    let effect = PlaneEffect {
        area: RoundedArea {
            rect: place.to_f64(),
            radii: Radii::SQUARE,
        },
        transform: *map,
        tint: [alpha; 4],
        color: TextureColor::adapted(adapt),
    };
    let commit = layer_plane_commit(layer.revision, map, alpha, &adapt);
    PlaneElement::new(
        effects.id(&layer.id),
        commit,
        texture.clone(),
        Rectangle::from_size((f64::from(layer.rect.size.w), f64::from(layer.rect.size.h)).into()),
        Transform::Normal,
        effect,
    )
}

/// The surfaces of `window`'s popups, front to back, as Smithay's `Window::render_elements`
/// places them for its surface tree at `loc`, at `alpha` (none at 0: a window an overview
/// mode hides in place, K6 of judgment-log 142).
pub(super) fn popup_elements<R>(
    r: &mut R,
    window: &Window,
    loc: SmithayPoint<i32, Physical>,
    scale: Scale<f64>,
    alpha: f32,
) -> Vec<SurfaceElement<R>>
where
    R: Renderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    let Some(toplevel) = window.toplevel().filter(|_| alpha > 0.0) else {
        return Vec::new();
    };
    PopupManager::popups_for_surface(toplevel.wl_surface())
        .flat_map(|(popup, offset)| {
            let offset = (window.geometry().loc + offset - popup.geometry().loc)
                .to_physical_precise_round(scale);
            render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<R>>(
                r,
                popup.wl_surface(),
                loc + offset,
                scale,
                alpha,
                Kind::Unspecified,
            )
        })
        .map(SurfaceElement)
        .collect()
}

/// The elements of the surface tree of `tree` on `out`, front to back: its origin is snapped
/// to the output's pixel grid and the tree is drawn at the output scale, in its colors
/// adapted as one root (a drag's icon, an input method's popup: m5b-plan 4.2's table of
/// roots). Left out (and reported in `unplaced`) if its location does not fit the output's
/// physical coordinates.
pub(crate) fn surface_tree_elements<R>(
    r: &mut R,
    tree: &SceneSurface,
    out: &OutputFrame,
    color: &SceneColor,
) -> SceneElements<R>
where
    R: EffectRenderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    let root = color.tree(&tree.surface);
    match surface_tree_surfaces(r, tree, out) {
        Ok(surfaces) => SceneElements {
            elements: surfaces
                .into_iter()
                .map(|e| colored_element(e.0, &root))
                .collect(),
            unplaced: Vec::new(),
        },
        Err(e) => SceneElements {
            elements: Vec::new(),
            unplaced: vec![e],
        },
    }
}

/// The elements of the session lock's surface tree `tree` on `out`, front to back, as
/// [`surface_tree_elements`] makes them, its surface a candidate for scanout if it is the
/// frame's `scanout` target (ADR-028 decision 9) and drawn as it is.
pub(crate) fn lock_surface_elements<R>(
    r: &mut R,
    tree: &SceneSurface,
    out: &OutputFrame,
    scanout: Option<&ScanoutTarget>,
    color: &SceneColor,
) -> SceneElements<R>
where
    R: EffectRenderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    let root = color.tree(&tree.surface);
    match tree_surfaces(r, tree, out, surface_kind(scanout)) {
        Ok(surfaces) => SceneElements {
            elements: surfaces
                .into_iter()
                .map(|e| colored_element(e.0, &root))
                .collect(),
            unplaced: Vec::new(),
        },
        Err(e) => SceneElements {
            elements: Vec::new(),
            unplaced: vec![e],
        },
    }
}

/// The surfaces of the surface tree of `tree` on `out`, front to back, as
/// [`surface_tree_elements`] places them; an error if its location does not fit the
/// output's physical coordinates.
pub(crate) fn surface_tree_surfaces<R>(
    r: &mut R,
    tree: &SceneSurface,
    out: &OutputFrame,
) -> Result<Vec<SurfaceElement<R>>, GeomError>
where
    R: Renderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    tree_surfaces(r, tree, out, KindEvaluation::Static(Kind::Unspecified))
}

/// The surfaces of `tree` on `out`, as [`surface_tree_surfaces`] places them, each of the
/// kind `kind` evaluates for it.
fn tree_surfaces<R>(
    r: &mut R,
    tree: &SceneSurface,
    out: &OutputFrame,
    kind: KindEvaluation,
) -> Result<Vec<SurfaceElement<R>>, GeomError>
where
    R: Renderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    let loc = point_to_smithay(out.snap(tree.loc)?);
    Ok(
        render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<R>>(
            r,
            &tree.surface,
            loc,
            render_scale_to_smithay(out.scale()),
            1.0,
            kind,
        )
        .into_iter()
        .map(SurfaceElement)
        .collect(),
    )
}

/// The elements of the layer-shell surfaces of `scene` in `layer` on `out`, front to back,
/// each surface's popups in front of it: the origin of each surface is snapped to the
/// output's pixel grid and the surface is drawn at the output scale. A surface whose
/// location does not fit the output's physical coordinates is left out (and reported in
/// `unplaced`).
pub(crate) fn layer_elements<R>(
    r: &mut R,
    scene: &SceneSnapshot,
    layer: SceneLayer,
    out: &OutputFrame,
    color: &SceneColor,
) -> SceneElements<R>
where
    R: EffectRenderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    let scale = render_scale_to_smithay(out.scale());
    let (mut elements, mut unplaced) = if layer == SceneLayer::Overlay {
        let ghosts = ghosts_on(r, &scene.overlay_ghosts, scene.effects, out, color);
        (ghosts.elements, ghosts.unplaced)
    } else {
        (Vec::new(), Vec::new())
    };
    for shown in scene.layers.iter().filter(|shown| shown.layer == layer) {
        // A layer surface and its popups are adapted as one root, each surface on its own.
        let root = color.layer_surface(&shown.surface);
        match out.snap(shown.loc) {
            Ok(loc) => elements.extend(
                shown
                    .surface
                    .render_elements::<WaylandSurfaceRenderElement<R>>(
                        r,
                        point_to_smithay(loc),
                        scale,
                        shown.alpha as f32,
                    )
                    .into_iter()
                    .map(|e| colored_element(e, &root)),
            ),
            Err(e) => unplaced.push(e),
        }
    }
    SceneElements { elements, unplaced }
}

/// The elements of window `w`'s decoration on `out`, front to back: its UI decoration's
/// pieces where they rest, or `under` an effect, mapped with the window; none before the
/// frame's preparation made them.
/// The pieces are where the frame's preparation placed them (`app::ui::paint::frames`): the
/// surface tree's origin `_loc` and the output `_out` are not read.
fn window_decoration<R>(
    w: &SceneWindow,
    _loc: SmithayPoint<i32, Physical>,
    _out: &OutputFrame,
    under: Option<UiUnder<'_>>,
) -> Result<Vec<OutputElement<R>>, GeomError>
where
    R: EffectRenderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    let Some(decoration) = &w.decoration else {
        return Ok(Vec::new());
    };
    let pieces = decoration
        .ui
        .pieces
        .as_ref()
        .and_then(|p| p.downcast_ref::<Vec<UiPiece<R::TextureId>>>());
    Ok(pieces.map_or_else(Vec::new, |pieces| {
        ui_elements::<R>(pieces, under)
            .into_iter()
            .map(OutputElement::Ui)
            .collect()
    }))
}

/// Where window `w`'s UI decoration's box (`insets` around its geometry) lies on `out`: its
/// top-left in the output's physical px, around the pixels its geometry covers there
/// ([`geometry_pixels`]).
pub(crate) fn ui_origin(
    w: &SceneWindow,
    out: &OutputFrame,
    insets: koke_ui::Insets,
) -> Result<Point<f64, OutputPhysical>, GeomError> {
    ui_origin_at(&w.window, w.tree_origin(out)?, out, insets)
}

/// [`ui_origin`] of `window` whose surface tree's origin is at `tree` on `out`.
pub(crate) fn ui_origin_at(
    window: &Window,
    tree: SmithayPoint<i32, Physical>,
    out: &OutputFrame,
    insets: koke_ui::Insets,
) -> Result<Point<f64, OutputPhysical>, GeomError> {
    let inner = super::layer::client_geometry(window, tree, out.scale())?;
    let s = out.scale().as_f64();
    Ok(Point::new(
        f64::from(inner.loc.x) - f64::from(insets.left) * s,
        f64::from(inner.loc.y) - f64::from(insets.top) * s,
    ))
}

/// A surface of a window fx animates, drawn on a plane ([`PlaneElement`]), and the client
/// buffer it samples, which the frame holds until the GPU is done with it.
pub(crate) struct SurfacePlane<R: Renderer> {
    plane: PlaneElement<R>,
    buffer: Buffer,
    surface_id: Option<Id>,
    direct: Option<Box<DirectSurface<R>>>,
}

struct DirectSurface<R: Renderer> {
    element: WaylandSurfaceRenderElement<R>,
    look: CommitCounter,
}

impl<R: Renderer + ImportAll> DirectSurface<R> {
    fn previous(&self, painted: CommitCounter) -> Option<CommitCounter> {
        let native = self
            .element
            .current_commit()
            .distance(Some(CommitCounter::default()))?;
        // Smithay keeps four surface commits. An older commit needs a full redraw anyway.
        (native.saturating_sub(4)..=native)
            .rev()
            .map(CommitCounter::from)
            .find(|&source| commit_of(&(self.look, source)) == painted)
    }
}

impl<R: Renderer> SurfacePlane<R> {
    /// `plane`, which samples the client buffer `buffer`.
    pub(super) fn new(plane: PlaneElement<R>, buffer: Buffer) -> Self {
        Self {
            plane,
            buffer,
            surface_id: None,
            direct: None,
        }
    }
}

impl<R: Renderer> std::fmt::Debug for SurfacePlane<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SurfacePlane")
            .field("id", self.plane.id())
            .field("effect", self.plane.effect())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
impl<R: Renderer> SurfacePlane<R> {
    /// How its plane draws.
    pub(crate) fn effect(&self) -> &super::effect::PlaneEffect {
        self.plane.effect()
    }
}

impl<R: Renderer + ImportAll> Element for SurfacePlane<R> {
    fn id(&self) -> &Id {
        self.plane.id()
    }

    fn current_commit(&self) -> CommitCounter {
        self.plane.current_commit()
    }

    fn src(&self) -> Rectangle<f64, BufferCoords> {
        self.plane.src()
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.plane.geometry(scale)
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        if let Some(direct) = &self.direct
            && let Some(previous) = commit.and_then(|commit| direct.previous(commit))
        {
            let delta = direct.element.geometry(scale).loc - self.plane.geometry(scale).loc;
            return direct
                .element
                .damage_since(scale, Some(previous))
                .into_iter()
                .map(|r| Rectangle::new(r.loc + delta, r.size))
                .collect();
        }
        self.plane.damage_since(scale, commit)
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        self.plane.opaque_regions(scale)
    }

    fn alpha(&self) -> f32 {
        self.plane.alpha()
    }
}

impl<R: EffectRenderer + ImportAll> RenderElement<R> for SurfacePlane<R> {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), R::Error> {
        self.plane
            .draw(frame, src, dst, damage, opaque_regions, cache)
    }
}

/// A window's surface or layer drawn on a mesh ([`MeshElement`]), and the client buffer it
/// samples (none for a layer, whose draw holds its own), which the frame holds until the GPU
/// is done with it.
pub(crate) struct WindowMesh<R: Renderer> {
    mesh: MeshElement<R>,
    buffer: Option<Buffer>,
}

impl<R: Renderer> std::fmt::Debug for WindowMesh<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowMesh")
            .field("id", self.mesh.id())
            .field("effect", self.mesh.effect())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
impl<R: Renderer> WindowMesh<R> {
    /// How it draws.
    pub(crate) fn effect(&self) -> &MeshEffect {
        self.mesh.effect()
    }
}

impl<R: Renderer> Element for WindowMesh<R> {
    fn id(&self) -> &Id {
        self.mesh.id()
    }

    fn current_commit(&self) -> CommitCounter {
        self.mesh.current_commit()
    }

    fn src(&self) -> Rectangle<f64, BufferCoords> {
        self.mesh.src()
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.mesh.geometry(scale)
    }

    fn alpha(&self) -> f32 {
        self.mesh.alpha()
    }
}

impl<R: EffectRenderer> RenderElement<R> for WindowMesh<R> {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), R::Error> {
        self.mesh
            .draw(frame, src, dst, damage, opaque_regions, cache)
    }
}

/// A Wayland surface element whose opaque regions lie within its own geometry and cover
/// only what it draws opaquely ([`surely_opaque`]).
///
/// Smithay scales each opaque rectangle of a surface with its own rounding, so at a
/// fractional scale one can reach a pixel past the element's geometry. The damage tracker
/// would then neither clear that pixel (opaque) nor draw it (outside the element), and a
/// full frame would not cover the output. Within the geometry, a side inside the surface can
/// claim a pixel its buffer shows translucent, which nothing behind is drawn under (H1-2).
#[derive(Debug)]
pub(crate) struct SurfaceElement<R: Renderer>(pub(super) WaylandSurfaceRenderElement<R>);

impl<R: Renderer + ImportAll> SurfaceElement<R> {
    /// The client buffer the element samples.
    pub(crate) fn buffer(&self) -> &Buffer {
        self.0.buffer()
    }

    /// Smithay's element of the surface.
    pub(crate) fn surface(&self) -> &WaylandSurfaceRenderElement<R> {
        &self.0
    }
}

impl<R: Renderer + ImportAll> Element for SurfaceElement<R> {
    fn id(&self) -> &Id {
        self.0.id()
    }

    fn current_commit(&self) -> CommitCounter {
        self.0.current_commit()
    }

    fn location(&self, scale: Scale<f64>) -> SmithayPoint<i32, Physical> {
        self.0.location(scale)
    }

    fn src(&self) -> Rectangle<f64, BufferCoords> {
        self.0.src()
    }

    fn transform(&self) -> Transform {
        self.0.transform()
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.0.geometry(scale)
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        self.0.damage_since(scale, commit)
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        let own = Rectangle::from_size(self.0.geometry(scale).size);
        self.0
            .opaque_regions(scale)
            .into_iter()
            .filter_map(|r| surely_opaque(r, own, scale))
            .collect()
    }

    fn alpha(&self) -> f32 {
        self.0.alpha()
    }

    fn kind(&self) -> Kind {
        self.0.kind()
    }

    fn is_framebuffer_effect(&self) -> bool {
        self.0.is_framebuffer_effect()
    }
}

impl<R> RenderElement<R> for SurfaceElement<R>
where
    R: Renderer + ImportAll,
    R::TextureId: Texture + 'static,
{
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), R::Error> {
        self.0.draw(frame, src, dst, damage, opaque_regions, cache)
    }

    fn underlying_storage(&self, renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        self.0.underlying_storage(renderer)
    }

    fn capture_framebuffer(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        cache: &UserDataMap,
    ) -> Result<(), R::Error> {
        self.0.capture_framebuffer(frame, src, dst, cache)
    }
}

/// Where an animated window's elements go: from where its frame rests on the output
/// (physical pixels) to where its frame is drawn, scaling about the resting corner.
#[derive(Copy, Clone, Debug, PartialEq)]
struct EffectMap {
    origin: SmithayPoint<i32, Physical>,
    scale: Scale<f64>,
    offset: SmithayPoint<i32, Physical>,
}

impl EffectMap {
    const IDENTITY: Self = Self {
        origin: SmithayPoint::new(0, 0),
        scale: Scale { x: 1.0, y: 1.0 },
        offset: SmithayPoint::new(0, 0),
    };
    fn new(rest: Rect<i32, OutputPhysical>, drawn: Rect<i32, OutputPhysical>) -> Self {
        let ratio = |to: i32, from: i32| {
            if from == 0 {
                1.0
            } else {
                f64::from(to) / f64::from(from)
            }
        };
        let (rest, drawn) = (rect_to_smithay(rest), rect_to_smithay(drawn));
        Self {
            origin: rest.loc,
            scale: Scale {
                x: ratio(drawn.size.w, rest.size.w),
                y: ratio(drawn.size.h, rest.size.h),
            },
            offset: drawn.loc - rest.loc,
        }
    }

    /// Where `rect` (physical, of the frame at rest) is drawn, in whole pixels.
    fn rect(&self, mut rect: Rectangle<i32, Physical>) -> Rectangle<i32, Physical> {
        rect.loc -= self.origin;
        rect = rect.to_f64().upscale(self.scale).to_i32_round();
        rect.loc += self.origin + self.offset;
        rect
    }
}

#[derive(Copy, Clone, Debug)]
struct SurfaceCrop {
    place: Rect<i32, OutputPhysical>,
    src: Rectangle<f64, BufferCoords>,
}

impl SurfaceCrop {
    fn new<R: Renderer + ImportAll>(
        surface: &WaylandSurfaceRenderElement<R>,
        scale: Scale<f64>,
        clip: Rectangle<i32, Physical>,
    ) -> Option<Self> {
        let geometry = surface.geometry(scale);
        let place = rect_from_smithay(geometry)
            .ok()?
            .intersection(&rect_from_smithay(clip).ok()?)?;
        let src = cropped_src(surface.src(), surface.transform(), geometry, place.to_f64());
        Some(Self { place, src })
    }
}

/// A surface of a window fx animates: the plain surface element drawn where the window's
/// frame is drawn, under its own id ([`EffectNamespace`]), or in `color` (a YCbCr buffer's
/// decode, which no plane or mesh samples, or any decode a mesh would not apply, and its
/// root's adaptation) through the renderer's `ColorRenderer::draw_surface_color`. Never
/// scanned out.
#[derive(Debug)]
pub(crate) struct EffectElement<R: Renderer> {
    id: Id,
    surface: SurfaceElement<R>,
    map: EffectMap,
    color: Option<TextureColor>,
    crop: Option<SurfaceCrop>,
}

impl<R: Renderer + ImportAll> Element for EffectElement<R> {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.crop.map_or_else(
            || self.surface.current_commit(),
            |crop| commit_of(&(self.surface.current_commit(), crop.src)),
        )
    }

    fn location(&self, scale: Scale<f64>) -> SmithayPoint<i32, Physical> {
        self.geometry(scale).loc
    }

    fn src(&self) -> Rectangle<f64, BufferCoords> {
        self.crop
            .map_or_else(|| self.surface.src(), |crop| crop.src)
    }

    fn transform(&self) -> Transform {
        self.surface.transform()
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.map.rect(self.crop.map_or_else(
            || self.surface.geometry(scale),
            |crop| rect_to_smithay(crop.place),
        ))
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        if self.crop.is_some() {
            return if commit == Some(self.current_commit()) {
                DamageSet::default()
            } else {
                DamageSet::from_slice(&[Rectangle::from_size(self.geometry(scale).size)])
            };
        }
        self.surface
            .damage_since(scale, commit)
            .into_iter()
            .map(|rect| rect.to_f64().upscale(self.map.scale).to_i32_up())
            .collect()
    }

    /// The surface's, when the element is only moved; none when it is scaled, whose
    /// whole-pixel rounding could claim a pixel the element does not draw.
    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        if self.crop.is_some() || self.map.scale != Scale::from(1.0) {
            return OpaqueRegions::default();
        }
        self.surface.opaque_regions(scale)
    }

    fn alpha(&self) -> f32 {
        self.surface.alpha()
    }

    fn kind(&self) -> Kind {
        self.surface.kind()
    }
}

impl<R> RenderElement<R> for EffectElement<R>
where
    R: ColorRenderer + ImportAll,
    R::TextureId: Texture + 'static,
{
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), R::Error> {
        match (self.color, self.surface.0.texture()) {
            (Some(color), WaylandSurfaceTexture::Texture(texture)) => R::draw_surface_color(
                frame,
                texture,
                src,
                dst,
                damage,
                opaque_regions,
                self.surface.transform(),
                self.surface.alpha(),
                color,
            ),
            _ => self
                .surface
                .draw(frame, src, dst, damage, opaque_regions, cache),
        }
    }

    fn underlying_storage(&self, _renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

#[cfg(all(test, feature = "testkit"))]
mod tests {
    use koke_geom::{OutputFrame, Point, Scale120, Size, Transform};
    use smithay::backend::renderer::element::Element;
    use smithay::desktop::Window;
    use smithay::utils::Rectangle;
    use smithay::wayland::compositor::with_states;
    use smithay::wayland::shell::xdg::SurfaceCachedState;

    use super::{
        OutputElement, SceneElements, SceneLayer, SceneSnapshot, SceneWindow, surface_elements,
    };
    use crate::testkit::client::{ShmContents, TestClient};
    use crate::testkit::fixture::Fixture;
    use crate::testkit::recording::RecordingRenderer;

    /// The client's buffer (`testkit::client`).
    const BUFFER: (i32, i32) = (64, 48);

    /// The elements, when every window was placed.
    fn expect_placed(
        placed: SceneElements<RecordingRenderer>,
    ) -> Vec<OutputElement<RecordingRenderer>> {
        assert!(
            placed.unplaced.is_empty(),
            "positions fit: {:?}",
            placed.unplaced
        );
        placed.elements
    }

    /// One order for drawing and hit testing (m2-plan 3.16): the cursor, the start's fade
    /// (m4-plan E4) and the debug overlays above all and never hit, then the lock, the input method's popup (above the
    /// overlay panels, whose launchers' candidates it shows: I6), the overlay panels, an
    /// overview mode (never hit: it owns the pointer, m4-plan E9, E12), fullscreen windows, the
    /// top panels, the snap preview (never hit), the windows and the bottom and background
    /// panels.
    #[test]
    fn the_layers_go_front_to_back_in_one_order() {
        use SceneLayer::*;
        assert_eq!(
            SceneLayer::FRONT_TO_BACK,
            [
                Cursor,
                Fade,
                DebugOverlays,
                Lock,
                Annotations,
                ImePopup,
                Overlay,
                Overview,
                Fullscreen,
                Top,
                SnapPreview,
                Windows,
                Bottom,
                Background,
            ]
        );
        let hit: Vec<SceneLayer> = SceneLayer::FRONT_TO_BACK
            .into_iter()
            .filter(|layer| layer.hittable())
            .collect();
        assert_eq!(
            hit,
            [
                Lock, ImePopup, Overlay, Fullscreen, Top, Windows, Bottom, Background
            ]
        );
    }

    #[test]
    fn surface_elements_snap_to_output_grid() {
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
        let mut renderer = RecordingRenderer::new();

        // (scale, output origin, window position, snapped physical position)
        let cases = [
            (120, (0, 0), (10.4, 7.6), (10, 8)),
            (150, (0, 0), (10.3, 7.7), (13, 10)),
            (150, (100, 20), (110.5, 23.3), (13, 4)),
            (180, (0, 0), (10.5, -3.3), (16, -5)),
            (180, (-200, 0), (-190.4, 0.0), (14, 0)),
            (240, (0, 0), (10.25, 7.75), (21, 16)),
        ];
        for (wire, origin, (x, y), expected) in cases {
            let scale = Scale120::from_wire(wire).expect("a valid scale");
            let out = OutputFrame::new(
                Point::new(origin.0, origin.1),
                Size::new(1920, 1080).expect("a valid size"),
                scale,
                Transform::Normal,
            )
            .expect("a valid output frame");
            let scene = SceneSnapshot {
                windows: vec![SceneWindow {
                    window: window.clone(),
                    loc: Point::new(x, y),
                    decoration: None,
                    visual: None,
                    layer: None,
                    crossfade: None,
                }],
                ..SceneSnapshot::default()
            };

            let elements = expect_placed(surface_elements(
                &mut renderer,
                &scene,
                &out,
                &crate::elements::color::SceneColor::default(),
            ));

            let [element] = elements.as_slice() else {
                panic!("scale {wire}: one element: {elements:?}");
            };
            let geometry = element.geometry(scale.as_f64().into());
            assert_eq!(
                (geometry.loc.x, geometry.loc.y),
                expected,
                "scale {wire}, origin {origin:?}, window at ({x}, {y})"
            );
            let size = |v: i32| (f64::from(v) * scale.as_f64()).round() as i32;
            assert_eq!(
                (geometry.size.w, geometry.size.h),
                (size(BUFFER.0), size(BUFFER.1)),
                "scale {wire}"
            );
        }
    }

    #[test]
    fn a_rounded_client_is_a_plane_with_the_original_surface_id_and_rounded_damage() {
        use super::{SceneDecoration, SceneUi};
        use crate::elements::effect::Radii;

        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = fixture
            .map_toplevel_with(&mut client, ShmContents::Zero, |client, top| {
                client.set_opaque_region(top, [0, 0, BUFFER.0, BUFFER.1], &[])
            })
            .expect("a mapped opaque toplevel");
        let (id, record) = fixture.state().windows().iter().next().expect("one window");
        let window = record.window().clone();
        let scale = Scale120::from_wire(180).expect("a valid scale");
        let out = OutputFrame::new(
            Point::new(0, 0),
            Size::new(320, 240).expect("a valid size"),
            scale,
            Transform::Normal,
        )
        .expect("an output");
        let mut scene = SceneSnapshot {
            windows: vec![SceneWindow {
                window: window.clone(),
                loc: Point::new(10.0, 10.0),
                decoration: None,
                visual: None,
                layer: None,
                crossfade: None,
            }],
            ..SceneSnapshot::default()
        };
        let mut renderer = RecordingRenderer::new();
        let color = crate::elements::color::SceneColor::default();
        let plain = expect_placed(surface_elements(&mut renderer, &scene, &out, &color));
        let client_id = plain[0].id().clone();
        let mut ui = SceneUi::of(id);
        ui.client_radii = Radii::from_logical([0.0, 0.0, 7.0, 7.0], scale);
        scene.windows[0].decoration = Some(SceneDecoration { ui });
        let rounded = expect_placed(surface_elements(&mut renderer, &scene, &out, &color));
        let [OutputElement::Plane(plane)] = rounded.as_slice() else {
            panic!("expected a direct client plane: {rounded:?}");
        };
        assert_eq!(plane.id(), &client_id);
        assert_eq!(plane.effect().area.radii, Radii([0.0, 0.0, 10.5, 10.5]));
        assert!(!scene.windows[0].needs_client_layer(scale, &color.window(&window)));
        let corner = |x| Rectangle::new((x, 86).into(), (1, 1).into());
        let opaque = plane.opaque_regions(scale.as_f64().into());
        let at = plane.geometry(scale.as_f64().into()).loc;
        let absolute = opaque
            .iter()
            .map(|r| Rectangle::new(r.loc + at, r.size))
            .collect::<Vec<_>>();
        assert_eq!(absolute, scene.windows[0].surely_covered(&out));
        assert!(absolute.iter().any(|r| r.overlaps(corner(55))));
        assert!(
            !absolute
                .iter()
                .any(|r| r.overlaps(corner(15)) || r.overlaps(corner(110)))
        );
        let prev = plane.current_commit();
        client.redraw(toplevel, [8, 10, 2, 2]).unwrap();
        fixture.roundtrip(&mut client).unwrap();
        let partial = expect_placed(surface_elements(&mut renderer, &scene, &out, &color));
        let [OutputElement::Plane(plane)] = partial.as_slice() else {
            panic!("direct plane");
        };
        let damage = plane.damage_since(scale.as_f64().into(), Some(prev));
        let corner = plane.geometry(scale.as_f64().into()).loc;
        let absolute = damage
            .iter()
            .map(|r| Rectangle::new(r.loc + corner, r.size))
            .collect::<Vec<_>>();
        assert_eq!(absolute, [Rectangle::new((27, 30).into(), (3, 3).into())]);
        scene.windows[0]
            .decoration
            .as_mut()
            .unwrap()
            .ui
            .client_radii = Radii::from_logical([0.0, 0.0, 4.0, 4.0], scale);
        let changed = expect_placed(surface_elements(&mut renderer, &scene, &out, &color));
        assert_eq!(changed[0].id(), &client_id);
        assert_ne!(changed[0].current_commit(), plane.current_commit());
        let damaged = changed[0].damage_since(scale.as_f64().into(), Some(plane.current_commit()));
        assert_eq!(
            &*damaged,
            &[Rectangle::from_size(
                changed[0].geometry(scale.as_f64().into()).size
            )]
        );
    }

    #[test]
    fn a_multisurface_client_uses_a_cropped_layer_below_its_popup() {
        use super::{SceneDecoration, SceneUi, SceneWindowLayer};
        use crate::elements::effect::Radii;
        use crate::testkit::client::{PopupParent, PopupSpec};
        use smithay::backend::renderer::element::Id;
        use smithay::backend::{allocator::Fourcc, renderer::ImportMem};
        use std::rc::Rc;

        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let top = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        let child = client.create_subsurface(top, (-8, -4)).unwrap();
        client
            .attach_subsurface_shm(
                child,
                ShmContents::White {
                    width: 12,
                    height: 12,
                },
            )
            .unwrap();
        client
            .set_window_geometry(top, [0, 0, BUFFER.0, BUFFER.1])
            .unwrap();
        client.commit(top).unwrap();
        let popup = client
            .create_popup(
                PopupParent::Toplevel(top),
                PopupSpec::at((60, 46), (10, 10)),
            )
            .unwrap();
        client.commit_popup(popup).unwrap();
        fixture.roundtrip(&mut client).unwrap();
        client
            .ack_popup_and_attach(
                popup,
                ShmContents::White {
                    width: 10,
                    height: 10,
                },
            )
            .unwrap();
        fixture.roundtrip(&mut client).unwrap();
        let (id, record) = fixture.state().windows().iter().next().unwrap();
        let window = record.window().clone();
        let scale = Scale120::ONE;
        let out = frame(120);
        let mut renderer = RecordingRenderer::new();
        let color = crate::elements::color::SceneColor::default();
        assert_eq!(
            crate::elements::layer::client_layer_elements(
                &mut renderer,
                &window,
                (0, 0).into(),
                1.0.into(),
                &color,
            )
            .len(),
            2,
        );
        let texture = renderer
            .import_memory(&[0; 72 * 52 * 4], Fourcc::Argb8888, (72, 52).into(), false)
            .unwrap();
        let mut ui = SceneUi::of(id);
        ui.client_radii = Radii([0.0, 0.0, 7.0, 7.0]);
        let w = SceneWindow {
            window,
            loc: Point::new(10.0, 10.0),
            decoration: Some(SceneDecoration { ui }),
            visual: None,
            layer: Some(SceneWindowLayer {
                id: Id::new(),
                texture: Rc::new(texture),
                rect: Rectangle::new((-8, -4).into(), (72, 52).into()),
                scale,
                revision: 1,
            }),
            crossfade: None,
        };
        assert!(w.needs_client_layer(scale, &color.window(&w.window)));
        let scene = SceneSnapshot {
            windows: vec![w],
            ..SceneSnapshot::default()
        };
        let mut scene = scene;
        // UB4-1's documented fallback (the pool refused the layer, or it is not drawn yet):
        // each surface cut square to the client box, the toplevel's whole and the
        // subsurface's part inside it (its 12 x 12 at (2, 6) from (10, 10)).
        let layer = scene.windows[0].layer.take();
        let fallback = expect_placed(surface_elements(&mut renderer, &scene, &out, &color));
        let client = Rectangle::new((10, 10).into(), (64, 48).into());
        let crops = [client, Rectangle::new((10, 10).into(), (4, 8).into())];
        let mut cut: Vec<_> = fallback[1..]
            .iter()
            .map(|e| {
                assert!(
                    matches!(e, OutputElement::Effect(_)),
                    "a surface cut to the client box: {e:?}"
                );
                e.geometry(1.0.into())
            })
            .collect();
        cut.sort_by_key(|r| (r.size.w, r.size.h));
        assert_eq!(cut, [crops[1], crops[0]], "{fallback:?}");
        let rest =
            koke_geom::Rect::new(Point::new(10.0, 10.0), Size::new(64.0, 48.0).unwrap()).unwrap();
        scene.windows[0].visual = Some(super::VisualState {
            alpha: 0.5,
            ..super::VisualState::identity(rest)
        });
        let fallback = expect_placed(surface_elements(&mut renderer, &scene, &out, &color));
        assert!(matches!(fallback.first(), Some(OutputElement::Surface(_))));
        assert_eq!(fallback.len(), 3);
        let mut areas = Vec::new();
        for element in &fallback[1..] {
            let OutputElement::Plane(client) = element else {
                panic!("cropped client plane: {element:?}");
            };
            assert_eq!(client.effect().area.radii, Radii::SQUARE, "square corners");
            areas.push(client.effect().area.rect);
        }
        let crops = crops.map(|r| crate::geom_bridge::rect_from_smithay(r).unwrap().to_f64());
        areas.sort_by(|a, b| a.width().total_cmp(&b.width()));
        assert_eq!(areas, [crops[1], crops[0]]);
        scene.windows[0].visual = None;
        scene.windows[0].layer = layer;
        let elements = expect_placed(surface_elements(&mut renderer, &scene, &out, &color));
        let [OutputElement::Surface(popup), OutputElement::Picture(plane)] = elements.as_slice()
        else {
            panic!("expected an unmasked popup above one client plane: {elements:?}");
        };
        assert_eq!(popup.geometry(1.0.into()).size, (10, 10).into());
        assert_eq!(
            plane.src(),
            Rectangle::new((8.0, 4.0).into(), (64.0, 48.0).into())
        );
        assert_eq!(plane.effect().area.radii, Radii([0.0, 0.0, 7.0, 7.0]));
        assert_eq!(plane.surface_ids().len(), 2);
        assert!(!plane.surface_ids().contains(popup.id()));
    }

    #[test]
    fn a_solid_pixel_client_needs_the_composited_layer_even_at_matching_geometry() {
        use super::{SceneDecoration, SceneUi};
        use crate::elements::effect::Radii;
        let mut fixture = Fixture::new().expect("a fixture");
        fixture.offer_single_pixel_buffers();
        let mut client = fixture.connect().expect("a client");
        let top = fixture.map_toplevel(&mut client).unwrap();
        client.set_window_geometry(top, [0, 0, 1, 1]).unwrap();
        let _pixel = client.attach_white_pixel(top).unwrap();
        fixture.roundtrip(&mut client).unwrap();
        let (id, record) = fixture.state().windows().iter().next().unwrap();
        let mut ui = SceneUi::of(id);
        ui.client_radii = Radii([0.5; 4]);
        let window = SceneWindow {
            window: record.window().clone(),
            loc: Point::new(10.0, 10.0),
            decoration: Some(SceneDecoration { ui }),
            visual: None,
            layer: None,
            crossfade: None,
        };
        assert_eq!(window.window.geometry().size, (1, 1).into());
        let color = crate::elements::color::SceneColor::default();
        assert!(window.needs_client_layer(Scale120::ONE, &color.window(&window.window)));
    }

    #[test]
    fn a_single_pixel_surface_shows_its_back_as_a_projected_fill() {
        use crate::fx::{Tilt, VisualState};
        use koke_geom::Rect;

        let mut fixture = Fixture::new().unwrap();
        fixture.offer_single_pixel_buffers();
        let mut client = fixture.connect().unwrap();
        let top = fixture.map_toplevel(&mut client).unwrap();
        client.set_window_geometry(top, [0, 0, 1, 1]).unwrap();
        let _pixel = client.attach_white_pixel(top).unwrap();
        fixture.roundtrip(&mut client).unwrap();
        let (_, record) = fixture.state().windows().iter().next().unwrap();
        let rest = Rect::from_edges(10.0, 10.0, 11.0, 11.0).unwrap();
        let scene = SceneSnapshot {
            windows: vec![SceneWindow {
                window: record.window().clone(),
                loc: rest.origin(),
                decoration: None,
                visual: Some(VisualState {
                    tilt: Tilt::default().rotated(2.4, 0.2),
                    ..VisualState::identity(rest)
                }),
                layer: None,
                crossfade: None,
            }],
            ..SceneSnapshot::default()
        };
        let elements = expect_placed(surface_elements(
            &mut RecordingRenderer::new(),
            &scene,
            &frame(120),
            &crate::elements::color::SceneColor::default(),
        ));
        let [OutputElement::Shape(fill)] = elements.as_slice() else {
            panic!("expected a projected fill: {elements:?}");
        };
        let rect = Rect::from_edges(10.0, 10.0, 11.0, 11.0).unwrap();
        let quad = fill.place().map.project(rect).unwrap();
        assert!(!quad.faces_front());
    }

    /// Maps `count` toplevels on one client and returns their windows.
    fn mapped_windows(count: usize) -> (Fixture, TestClient, Vec<Window>) {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        for _ in 0..count {
            fixture
                .map_toplevel(&mut client)
                .expect("a mapped toplevel");
        }
        let windows = fixture
            .state()
            .windows()
            .iter()
            .map(|(_, record)| record.window().clone())
            .collect();
        (fixture, client, windows)
    }

    fn frame(wire: u32) -> OutputFrame {
        OutputFrame::new(
            Point::new(0, 0),
            Size::new(640, 480).expect("a valid size"),
            Scale120::from_wire(wire).expect("a valid scale"),
            Transform::Normal,
        )
        .expect("a valid output frame")
    }

    #[test]
    fn a_tilted_client_its_layer_and_crossfade_share_one_output_plane() {
        use super::{SceneCrossfade, SceneSample, SceneWindowLayer};
        use crate::elements::commit::oracle::Moved;
        use crate::elements::effect::SnapshotKey;
        use crate::fx::{Tilt, VisualState};
        use koke_color::OutputAdapt;
        use koke_geom::Rect;
        use smithay::backend::renderer::element::Id;
        use std::rc::Rc;

        let (_fixture, _client, windows) = mapped_windows(1);
        let out = OutputFrame::new(
            Point::new(-200, 30),
            Size::new(640, 480).unwrap(),
            Scale120::from_wire(180).unwrap(),
            Transform::Normal,
        )
        .unwrap();
        let rest = Rect::from_edges(-140.0, 70.0, -76.0, 118.0).unwrap();
        let visual = VisualState {
            rotation: 0.2,
            tilt: Tilt::default().rotated(0.4, -0.25),
            ..VisualState::identity(rest)
        };
        let mut scene = SceneSnapshot {
            windows: vec![SceneWindow {
                window: windows[0].clone(),
                loc: rest.origin(),
                decoration: None,
                visual: Some(visual.clone()),
                layer: None,
                crossfade: None,
            }],
            ..SceneSnapshot::default()
        };
        let mut renderer = RecordingRenderer::new();
        let color = crate::elements::color::SceneColor::default();
        let client = expect_placed(surface_elements(&mut renderer, &scene, &out, &color));
        let [OutputElement::Plane(plane)] = client.as_slice() else {
            panic!("expected a projected client: {client:?}");
        };
        let map = plane.effect().transform;
        assert!(!map.is_affine());
        for corner in [(90, 60), (186, 60), (186, 132), (90, 132)] {
            let p = Point::new(corner.0, corner.1);
            let projected = visual.projection().map(out.physical_to_global(p)).unwrap();
            let drawn = map
                .map(Point::new(f64::from(p.x()), f64::from(p.y())))
                .unwrap();
            assert!((drawn.x() - (projected.x() + 200.0) * 1.5).abs() < 1e-9);
            assert!((drawn.y() - (projected.y() - 30.0) * 1.5).abs() < 1e-9);
        }

        let texture = renderer.add_snapshot(SnapshotKey(9400), (96, 72).into());
        scene.windows[0].layer = Some(SceneWindowLayer {
            id: Id::new(),
            texture: Rc::new(texture),
            rect: Rectangle::from_size((96, 72).into()),
            scale: out.scale(),
            revision: 1,
        });
        let layer = super::layer_plane::<RecordingRenderer>(
            &scene.windows[0],
            (90, 60).into(),
            &out,
            &map,
            1.0,
            OutputAdapt::sample(),
            scene.effects,
        )
        .expect("a projected layer");
        assert_eq!(layer.effect().transform, map);

        let mut sample = |key| {
            renderer.add_snapshot(key, BUFFER.into());
            SceneSample {
                key,
                src: Rectangle::from_size((64.0, 48.0).into()),
                revision: 1,
                decodes: Vec::new(),
            }
        };
        scene.windows[0].crossfade = Some(SceneCrossfade {
            old: sample(SnapshotKey(9401)),
            new: Some(sample(SnapshotKey(9402))),
            id: Id::new(),
            t: 0.5,
            old_clip: None,
        });
        let faded = expect_placed(surface_elements(&mut renderer, &scene, &out, &color));
        let [OutputElement::Picture(picture)] = faded.as_slice() else {
            panic!("expected a projected crossfade: {faded:?}");
        };
        assert_eq!(picture.effect().transform, map);

        for yaw in [std::f64::consts::FRAC_PI_2, 2.4] {
            scene.windows[0].visual.as_mut().unwrap().tilt = Tilt::default().rotated(yaw, 0.0);
            let drawn = expect_placed(surface_elements(&mut renderer, &scene, &out, &color));
            if yaw == std::f64::consts::FRAC_PI_2 {
                assert!(drawn.is_empty(), "edge-on crossfade: {drawn:?}");
            } else {
                let [OutputElement::Picture(back)] = drawn.as_slice() else {
                    panic!("expected the back of the crossfade: {drawn:?}");
                };
                let effect = back.effect();
                assert!(
                    !effect
                        .transform
                        .project(effect.area.rect)
                        .unwrap()
                        .faces_front()
                );
                assert_ne!(back.current_commit(), picture.current_commit());
            }
        }
    }

    #[test]
    fn a_decorated_window_disappears_edge_on_and_reappears_mirrored() {
        use super::{SceneDecoration, SceneUi, UiElement, UiPiece};
        use crate::elements::effect::{Radii, RoundedArea, SdfShape};
        use crate::fx::{Tilt, VisualState};
        use crate::testkit::recording::RecordingTexture;
        use koke_geom::{Affine2, Rect};
        use smithay::backend::renderer::Color32F;
        use smithay::backend::renderer::element::Id;
        use std::f64::consts::{FRAC_PI_2, PI};
        use std::rc::Rc;

        let (fixture, _client, windows) = mapped_windows(1);
        let (id, _) = fixture.state().windows().iter().next().unwrap();
        let mut ui = SceneUi::of(id);
        ui.pieces = Some(Rc::new(vec![UiPiece::<RecordingTexture>::Shape {
            id: Id::new(),
            shape: SdfShape::Shadow {
                area: RoundedArea {
                    rect: Rect::from_edges(0.0, 0.0, 64.0, 48.0).unwrap(),
                    radii: Radii::SQUARE,
                },
                sigma: 4.0,
                color: Color32F::BLACK,
                cutout: None,
            },
            map: Affine2::identity(),
            clip: None,
            opaque: false,
        }]));
        let rest = Rect::from_edges(0.0, 0.0, 64.0, 48.0).unwrap();
        let mut scene = SceneSnapshot {
            windows: vec![SceneWindow {
                window: windows[0].clone(),
                loc: rest.origin(),
                decoration: Some(SceneDecoration { ui }),
                visual: None,
                layer: None,
                crossfade: None,
            }],
            ..SceneSnapshot::default()
        };
        let mut renderer = RecordingRenderer::new();
        let color = crate::elements::color::SceneColor::default();
        for (yaw, pitch, edge) in [
            (FRAC_PI_2, 0.0, true),
            (PI, 0.0, false),
            (0.0, -FRAC_PI_2, true),
            (0.0, -PI, false),
        ] {
            scene.windows[0].visual = Some(VisualState {
                tilt: Tilt::default().rotated(yaw, pitch),
                rotation: 0.3,
                ..VisualState::identity(rest)
            });
            let elements =
                expect_placed(surface_elements(&mut renderer, &scene, &frame(120), &color));
            if edge {
                assert!(elements.is_empty(), "edge-on: {elements:?}");
                continue;
            }
            let [
                OutputElement::Plane(client),
                OutputElement::Ui(UiElement::Shape(shadow)),
            ] = elements.as_slice()
            else {
                panic!("expected a mirrored client and shadow: {elements:?}");
            };
            let effect = client.effect();
            assert!(
                !effect
                    .transform
                    .project(effect.area.rect)
                    .unwrap()
                    .faces_front()
            );
            assert_eq!(shadow.place().map, effect.transform);
        }
    }

    #[test]
    fn windows_stay_front_to_back() {
        let (_fixture, _client, windows) = mapped_windows(2);
        let [a, b] = windows.as_slice() else {
            panic!("two windows: {windows:?}");
        };
        let out = frame(120);
        let mut renderer = RecordingRenderer::new();
        let at = |window: &Window, x: f64| SceneWindow {
            window: window.clone(),
            loc: Point::new(x, 0.0),
            decoration: None,
            visual: None,
            layer: None,
            crossfade: None,
        };

        for (front, back) in [(a, b), (b, a)] {
            let scene = SceneSnapshot {
                windows: vec![at(front, 10.0), at(back, 200.0)],
                ..SceneSnapshot::default()
            };
            let elements = expect_placed(surface_elements(
                &mut renderer,
                &scene,
                &out,
                &crate::elements::color::SceneColor::default(),
            ));
            let xs: Vec<i32> = elements
                .iter()
                .map(|e| e.geometry(1.0.into()).loc.x)
                .collect();
            assert_eq!(xs, [10, 200], "the front window's elements come first");
        }
    }

    #[test]
    fn location_is_the_window_geometry_corner() {
        let (_fixture, _client, windows) = mapped_windows(1);
        let [window] = windows.as_slice() else {
            panic!("one window: {windows:?}");
        };
        let surface = window
            .toplevel()
            .expect("an xdg toplevel")
            .wl_surface()
            .clone();
        // As if the client had committed xdg_surface.set_window_geometry(4, 2, 40, 30).
        with_states(&surface, |states| {
            states
                .cached_state
                .get::<SurfaceCachedState>()
                .current()
                .geometry = Some(Rectangle::new((4, 2).into(), (40, 30).into()));
        });
        assert_eq!(window.geometry().loc, (4, 2).into());
        let mut renderer = RecordingRenderer::new();
        let scene = SceneSnapshot {
            windows: vec![SceneWindow {
                window: window.clone(),
                loc: Point::new(10.0, 10.0),
                decoration: None,
                visual: None,
                layer: None,
                crossfade: None,
            }],
            ..SceneSnapshot::default()
        };

        // (scale, the surface origin (6, 8) snapped)
        for (wire, expected) in [(120, (6, 8)), (180, (9, 12))] {
            let scale = Scale120::from_wire(wire).expect("a valid scale");
            let elements = expect_placed(surface_elements(
                &mut renderer,
                &scene,
                &frame(wire),
                &crate::elements::color::SceneColor::default(),
            ));

            let [element] = elements.as_slice() else {
                panic!("scale {wire}: one element: {elements:?}");
            };
            let loc = element.geometry(scale.as_f64().into()).loc;
            assert_eq!((loc.x, loc.y), expected, "scale {wire}");
        }
    }

    /// F3-4 of the m8 R2 review: a square surface fx draws on a plane or a mesh is drawn at
    /// fx's alpha times its wp_alpha_modifier_v1 multiplier, as a rounded client's is: a
    /// window at half its alpha faded by fx to 0.7 is drawn at 0.35, not at fx's 0.7.
    #[test]
    fn fx_draws_a_square_surface_at_its_alpha_modifiers_multiplier_too() {
        use koke_geom::Rect;

        use super::VisualState;
        use crate::fx::Squeeze;

        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        client
            .set_alpha_multiplier(toplevel, u32::MAX / 2)
            .expect("the alpha modifier");
        client.commit(toplevel).expect("a commit");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        let window = (fixture.state().windows().iter().next())
            .map(|(_, record)| record.window().clone())
            .expect("one window");
        let rest = Rect::new(
            Point::new(10.0, 10.0),
            Size::new(f64::from(BUFFER.0), f64::from(BUFFER.1)).expect("a size"),
        )
        .expect("a rect");
        let faded = VisualState {
            alpha: 0.7,
            ..VisualState::identity(rest)
        };
        let squeezed = VisualState {
            squeeze: Some(Squeeze {
                into: Rect::new(Point::new(0.0, 0.0), Size::new(8.0, 8.0).expect("a size"))
                    .expect("a target"),
                t: 0.25,
            }),
            ..faded.clone()
        };
        let mut renderer = RecordingRenderer::new();
        for (case, visual) in [("on a plane", faded), ("on a mesh", squeezed)] {
            let scene = SceneSnapshot {
                windows: vec![SceneWindow {
                    window: window.clone(),
                    loc: Point::new(10.0, 10.0),
                    decoration: None,
                    visual: Some(visual),
                    layer: None,
                    crossfade: None,
                }],
                ..SceneSnapshot::default()
            };
            let elements = expect_placed(surface_elements(
                &mut renderer,
                &scene,
                &frame(120),
                &crate::elements::color::SceneColor::default(),
            ));
            let tint = match elements.as_slice() {
                [OutputElement::Plane(plane)] => plane.effect().tint,
                [OutputElement::Mesh(mesh)] => mesh.effect().tint,
                _ => panic!("{case}: one plane or mesh: {elements:?}"),
            };
            assert!(
                tint.iter().all(|a| (a - 0.35).abs() < 1e-4),
                "{case}: 0.7 x 0.5, not fx's alpha alone: {tint:?}"
            );
        }
    }

    /// Smithay rounds each opaque rectangle on its own: at scale 1.5 the parts of a
    /// notched region reach one pixel past the element (5 + round(61 * 1.5) = 97 > 96).
    #[test]
    fn opaque_regions_stay_within_the_element() {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        fixture
            .map_toplevel_with(&mut client, ShmContents::Zero, |c, t| {
                c.set_opaque_region(t, [0, 0, BUFFER.0, BUFFER.1], &[[0, 0, 3, 3]])
            })
            .expect("a mapped toplevel");
        let window = fixture
            .state()
            .windows()
            .iter()
            .map(|(_, record)| record.window().clone())
            .next()
            .expect("one window");
        let scene = SceneSnapshot {
            windows: vec![SceneWindow {
                window,
                loc: Point::new(0.0, 0.0),
                decoration: None,
                visual: None,
                layer: None,
                crossfade: None,
            }],
            ..SceneSnapshot::default()
        };
        let scale = Scale120::from_wire(180).expect("a valid scale");

        let elements = expect_placed(surface_elements(
            &mut RecordingRenderer::new(),
            &scene,
            &frame(180),
            &crate::elements::color::SceneColor::default(),
        ));

        let [OutputElement::Surface(element)] = elements.as_slice() else {
            panic!("one surface element: {elements:?}");
        };
        let scale = scale.as_f64().into();
        let own = Rectangle::from_size(element.geometry(scale).size);
        let unclipped = element.0.opaque_regions(scale);
        assert!(
            unclipped.iter().any(|r| r.intersection(own) != Some(*r)),
            "Smithay's regions reach past the element: {unclipped:?}, {own:?}"
        );
        let clipped = element.opaque_regions(scale);
        assert_eq!(clipped.len(), unclipped.len(), "{clipped:?}");
        assert!(
            clipped.iter().all(|r| r.intersection(own) == Some(*r)),
            "{clipped:?} lies within {own:?}"
        );
    }

    /// H1-2: at a fractional scale Smithay rounds each opaque rectangle of a surface on its
    /// own, so a side inside the surface can claim a pixel the buffer shows translucent, under
    /// which nothing is drawn. At 1.25, a subsurface whose origin falls a quarter pixel into
    /// the grid (1.25) with the region x ∈ [2, 43) is drawn 80 pixels wide, its region over
    /// [2.5, 53.75); Smithay claims [3, 55), column 54 too. No pixel the element claims has its
    /// centre outside the drawn region, and the window's surface, opaque all over, still
    /// covers all of itself.
    #[test]
    fn a_fractional_scale_claims_no_pixel_past_the_drawn_opaque_region() {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = fixture
            .map_toplevel_with(&mut client, ShmContents::Zero, |c, t| {
                c.set_opaque_region(t, [0, 0, BUFFER.0, BUFFER.1], &[])
            })
            .expect("a mapped toplevel");
        let sub = client
            .create_subsurface(toplevel, (1, 0))
            .expect("a subsurface");
        client
            .set_opaque_region(sub, [2, 0, 41, BUFFER.1], &[])
            .expect("its opaque region");
        client
            .attach_subsurface_shm(sub, ShmContents::Zero)
            .expect("its buffer");
        client.commit(toplevel).expect("the parent's commit");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        fixture.settle(&mut [&mut client]).expect("settled");
        let window = fixture
            .state()
            .windows()
            .iter()
            .map(|(_, record)| record.window().clone())
            .next()
            .expect("one window");
        let scene = SceneSnapshot {
            windows: vec![SceneWindow {
                window,
                loc: Point::new(0.0, 0.0),
                decoration: None,
                visual: None,
                layer: None,
                crossfade: None,
            }],
            ..SceneSnapshot::default()
        };
        let scale = smithay::utils::Scale::from(1.25);

        let elements = expect_placed(surface_elements(
            &mut RecordingRenderer::new(),
            &scene,
            &frame(150),
            &crate::elements::color::SceneColor::default(),
        ));

        let surfaces: Vec<_> = elements
            .iter()
            .map(|e| match e {
                OutputElement::Surface(surface) => surface,
                other => panic!("a surface element: {other:?}"),
            })
            .collect();
        let [sub, root] = surfaces.as_slice() else {
            panic!("the subsurface and the window's surface: {elements:?}");
        };
        let geometry = sub.geometry(scale);
        assert_eq!((geometry.loc.x, geometry.size.w), (1, 80), "{geometry:?}");
        let per_pixel = f64::from(geometry.size.w) / f64::from(BUFFER.0);
        let drawn = (2.0 * per_pixel, 43.0 * per_pixel);
        let claimed = sub.opaque_regions(scale);
        assert!(!claimed.is_empty(), "the region is opaque");
        for r in claimed.iter() {
            for x in r.loc.x..r.loc.x + r.size.w {
                let centre = f64::from(x) + 0.5;
                assert!(
                    centre >= drawn.0 && centre < drawn.1,
                    "column {x} lies outside the drawn region {drawn:?}: {claimed:?}"
                );
            }
        }
        let own = Rectangle::from_size(root.geometry(scale).size);
        assert_eq!(root.opaque_regions(scale).to_vec(), [own]);
    }

    /// The window of [`an_opaque_region_at_a_fractional_scale_claims_no_translucent_column`]: a
    /// toplevel that claims nothing opaque, with two 7 x 48 subsurfaces of its client, one at
    /// (2, 0) opaque over x ∈ [2, 6) and one at (10, 0) opaque all over.
    fn two_narrow_subsurfaces() -> (Fixture, TestClient, Window) {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = fixture
            .map_toplevel_with(&mut client, ShmContents::Zero, |_, _| Ok(()))
            .expect("a mapped toplevel");
        let narrow = ShmContents::SizedPattern {
            width: 7,
            height: BUFFER.1,
        };
        for (at, region) in [
            ((2, 0), [2, 0, 4, BUFFER.1]),
            ((10, 0), [0, 0, 7, BUFFER.1]),
        ] {
            let sub = client
                .create_subsurface(toplevel, at)
                .expect("a subsurface");
            client
                .set_opaque_region(sub, region, &[])
                .expect("its opaque region");
            client
                .attach_subsurface_shm(sub, narrow)
                .expect("its buffer");
        }
        client.commit(toplevel).expect("the parent's commit");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        fixture.settle(&mut [&mut client]).expect("settled");
        let window = fixture
            .state()
            .windows()
            .iter()
            .map(|(_, record)| record.window().clone())
            .next()
            .expect("one window");
        (fixture, client, window)
    }

    /// The columns of `claimed` (rectangles in the space of `geometry`, a 7-wide surface's) whose
    /// centre lies outside where the surface draws its logical columns `region`.
    fn translucent_columns(
        claimed: &[Rectangle<i32, smithay::utils::Physical>],
        geometry: Rectangle<i32, smithay::utils::Physical>,
        region: (i32, i32),
    ) -> Vec<i32> {
        let per_pixel = f64::from(geometry.size.w) / 7.0;
        let drawn = (
            f64::from(region.0) * per_pixel,
            f64::from(region.1) * per_pixel,
        );
        claimed
            .iter()
            .flat_map(|r| r.loc.x - geometry.loc.x..r.loc.x - geometry.loc.x + r.size.w)
            .filter(|&x| {
                let centre = f64::from(x) + 0.5;
                centre < drawn.0 || centre >= drawn.1
            })
            .collect()
    }

    /// W8-R3#4 (H1-2's rest): at a fractional scale the side of an opaque region inside its
    /// surface may round onto the surface's edge. At 1.25 a 7-wide subsurface at a half pixel
    /// (2.5) is drawn 8 pixels wide from 3, its region x ∈ [2, 6) over [2.29, 6.86) of them;
    /// Smithay claims [3, 8), whose right side is the surface's edge though the region's is not:
    /// column 7 (centre 7.5) shows the buffer translucent. Neither the frame's element nor the
    /// scene's cover claims a column whose centre lies outside the drawn region; a surface
    /// opaque all over still covers all of itself, and at an integer scale the claim is the
    /// region's exactly.
    #[test]
    fn an_opaque_region_at_a_fractional_scale_claims_no_translucent_column() {
        let (_fixture, _client, window) = two_narrow_subsurfaces();
        let scene = SceneSnapshot {
            windows: vec![SceneWindow {
                window,
                loc: Point::new(0.0, 0.0),
                decoration: None,
                visual: None,
                layer: None,
                crossfade: None,
            }],
            ..SceneSnapshot::default()
        };
        let subsurfaces = |wire: u32| {
            let scale = smithay::utils::Scale::from(f64::from(wire) / 120.0);
            let elements = expect_placed(surface_elements(
                &mut RecordingRenderer::new(),
                &scene,
                &frame(wire),
                &crate::elements::color::SceneColor::default(),
            ));
            let mut subs: Vec<_> = elements
                .iter()
                .filter_map(|e| match e {
                    OutputElement::Surface(surface) => Some(surface),
                    _ => None,
                })
                .map(|s| (s.geometry(scale), s.opaque_regions(scale).to_vec()))
                .filter(|(geometry, _)| geometry.size.w < 20)
                .collect();
            subs.sort_by_key(|(geometry, _)| geometry.loc.x);
            let [(partly, partly_claimed), (whole, whole_claimed)] = subs.as_slice() else {
                panic!("the two subsurfaces: {subs:?}");
            };
            type Px = Rectangle<i32, smithay::utils::Physical>;
            let absolute = |geometry: Px, claimed: &[Px]| {
                (claimed.iter())
                    .map(|r| Rectangle::new(r.loc + geometry.loc, r.size))
                    .collect::<Vec<_>>()
            };
            (
                (*partly, absolute(*partly, partly_claimed)),
                (*whole, absolute(*whole, whole_claimed)),
            )
        };

        let ((partly, claimed), (whole, whole_claimed)) = subsurfaces(150);
        assert_eq!(
            (partly.loc.x, partly.size.w, whole.loc.x, whole.size.w),
            (3, 8, 13, 8),
            "drawn 8 px wide from a half pixel"
        );
        assert!(!claimed.is_empty(), "the region is opaque");
        assert_eq!(
            translucent_columns(&claimed, partly, (2, 6)),
            Vec::<i32>::new(),
            "the frame's element claims no translucent column: {claimed:?} of {partly:?}"
        );
        assert_eq!(
            whole_claimed,
            [whole],
            "a surface opaque all over covers all of itself"
        );
        let cover = scene.windows[0].surely_covered(&frame(150));
        let scene_claim: Vec<_> = cover
            .iter()
            .copied()
            .filter(|r| r.overlaps(partly))
            .collect();
        assert!(
            !scene_claim.is_empty(),
            "the scene's cover holds the region"
        );
        assert_eq!(
            translucent_columns(&scene_claim, partly, (2, 6)),
            Vec::<i32>::new(),
            "the scene's cover claims no translucent column: {cover:?}"
        );
        assert!(cover.contains(&whole), "{cover:?}");

        let ((partly, claimed), (whole, whole_claimed)) = subsurfaces(240);
        assert_eq!(
            claimed,
            [Rectangle::new(
                (partly.loc.x + 4, 0).into(),
                (8, 2 * BUFFER.1).into()
            )],
            "at scale 2 the region's own pixels: {partly:?}"
        );
        assert_eq!(whole_claimed, [whole]);
    }

    /// W8-R3#6 (UB4-2's rest): a declared crossfade's old contents whose mask the pool refused
    /// are the window's surfaces as they are (`SceneCrossfade::old_clip`): a user's shader that
    /// reads them (binding 1, `second = Old`) would show them outside the client's arcs, so
    /// their crossfade is the built-in one, which rounds them as it draws. Old contents drawn
    /// through the corners go to the shader as before.
    #[test]
    fn an_unmasked_old_image_draws_the_builtin_crossfade() {
        use koke_geom::Rect;
        use koke_render::{UserDrawKey, UserVertex, ops::UserValues};
        use smithay::backend::renderer::damage::OutputDamageTracker;
        use smithay::backend::renderer::element::Id;

        use super::{SceneCrossfade, SceneSample};
        use crate::elements::effect::{Radii, SnapshotKey};
        use crate::elements::layer::ClientClip;
        use crate::fx::{ShaderDrawn, ShaderLook, ShaderSecond, VisualState};
        use crate::testkit::recording::{RecordedOp, RecordingFramebuffer};

        let (_fixture, _client, windows) = mapped_windows(1);
        let out = frame(120);
        let mut renderer = RecordingRenderer::new();
        let (old, new) = (SnapshotKey(9401), SnapshotKey(9402));
        renderer.add_snapshot(old, BUFFER.into());
        renderer.add_snapshot(new, BUFFER.into());
        let rest = Rect::new(
            Point::new(100.0, 80.0),
            Size::new(f64::from(BUFFER.0), f64::from(BUFFER.1)).expect("a size"),
        )
        .expect("a frame");
        let vertex = UserVertex::Plane;
        let visual = VisualState {
            shader: Some(ShaderLook {
                key: [9; 32],
                effect: 1,
                values: Vec::new(),
                time: 0.25,
                second: Some(ShaderSecond::Old),
                drawn: Some(ShaderDrawn {
                    pipeline: UserDrawKey {
                        shader: [9; 32],
                        vertex,
                    },
                    values: UserValues::packed(&[], &[], vertex).expect("no values"),
                }),
            }),
            ..VisualState::identity(rest)
        };
        let sample = |key| SceneSample {
            key,
            src: Rectangle::from_size((f64::from(BUFFER.0), f64::from(BUFFER.1)).into()),
            revision: 1,
            decodes: Vec::new(),
        };
        let clip = ClientClip {
            rect: Rectangle::from_size(BUFFER.into()),
            radii: Radii([0.0, 0.0, 8.0, 8.0]),
        };
        let mut drawn = |old_clip: Option<ClientClip>| {
            let scene = SceneSnapshot {
                windows: vec![SceneWindow {
                    window: windows[0].clone(),
                    loc: rest.origin(),
                    decoration: None,
                    visual: Some(visual.clone()),
                    layer: None,
                    crossfade: Some(SceneCrossfade {
                        old: sample(old),
                        new: Some(sample(new)),
                        id: Id::new(),
                        t: 0.5,
                        old_clip,
                    }),
                }],
                ..SceneSnapshot::default()
            };
            let elements = expect_placed(surface_elements(
                &mut renderer,
                &scene,
                &out,
                &crate::elements::color::SceneColor::default(),
            ));
            let mut framebuffer = RecordingFramebuffer::new((640, 480).into());
            OutputDamageTracker::new((640, 480), 1.0, smithay::utils::Transform::Normal)
                .render_output(
                    &mut renderer,
                    &mut framebuffer,
                    0,
                    &elements,
                    smithay::backend::renderer::Color32F::new(0.0, 0.0, 0.0, 0.0),
                )
                .expect("the recording renderer does not fail");
            let ops: Vec<RecordedOp> = (renderer.take_frames().into_iter())
                .flat_map(|frame| frame.ops)
                .collect();
            let crossfades = (ops.iter())
                .filter(|op| matches!(op, RecordedOp::Crossfade { .. }))
                .count();
            let shaded = (ops.iter())
                .filter(|op| matches!(op, RecordedOp::User { .. }))
                .count();
            (crossfades, shaded)
        };

        assert_eq!(
            drawn(Some(clip)),
            (1, 0),
            "its old contents unmasked: the built-in crossfade"
        );
        assert_eq!(
            drawn(None),
            (0, 1),
            "drawn through its corners: the user's shader"
        );
    }

    /// W8-R3#4's other half: a raw layer's surfaces (a bent or captured window's,
    /// `elements::layer`) report what they surely cover as the frame's do, so a bent window's
    /// glass is drawn under the translucent column of
    /// [`an_opaque_region_at_a_fractional_scale_claims_no_translucent_column`] (`ClientCover`).
    #[test]
    fn a_raw_layers_cover_at_a_fractional_scale_claims_no_translucent_column() {
        use crate::elements::layer::window_layer_elements;
        use crate::elements::ui::aero::ClientCover;

        let (_fixture, _client, window) = two_narrow_subsurfaces();
        let scale = smithay::utils::Scale::from(1.25);
        let surfaces = window_layer_elements(
            &mut RecordingRenderer::new(),
            &window,
            (0, 0).into(),
            scale,
            &crate::elements::color::SceneColor::default(),
        );
        let mut subs: Vec<_> = surfaces
            .iter()
            .map(|s| s.geometry(scale))
            .filter(|geometry| geometry.size.w < 20)
            .collect();
        subs.sort_by_key(|geometry| geometry.loc.x);
        let [partly, whole] = subs.as_slice() else {
            panic!("the two subsurfaces: {subs:?}");
        };
        let cover = ClientCover::of_elements(&surfaces, scale);
        let claimed: Vec<_> = (cover.rects().iter().copied())
            .filter(|r| r.overlaps(*partly))
            .collect();
        assert!(!claimed.is_empty(), "the region is opaque: {cover:?}");
        assert_eq!(
            translucent_columns(&claimed, *partly, (2, 6)),
            Vec::<i32>::new(),
            "the raw layer claims no translucent column: {claimed:?} of {partly:?}"
        );
        assert!(cover.rects().contains(whole), "{cover:?}");
    }

    #[test]
    fn a_window_that_cannot_be_placed_is_left_out() {
        let (_fixture, _client, windows) = mapped_windows(2);
        let [a, b] = windows.as_slice() else {
            panic!("two windows: {windows:?}");
        };
        let scene = SceneSnapshot {
            windows: vec![
                SceneWindow {
                    window: a.clone(),
                    loc: Point::new(f64::NAN, 0.0),
                    decoration: None,
                    visual: None,
                    layer: None,
                    crossfade: None,
                },
                SceneWindow {
                    window: b.clone(),
                    loc: Point::new(20.0, 0.0),
                    decoration: None,
                    visual: None,
                    crossfade: None,
                    layer: None,
                },
            ],
            ..SceneSnapshot::default()
        };

        let placed = surface_elements(
            &mut RecordingRenderer::new(),
            &scene,
            &frame(120),
            &crate::elements::color::SceneColor::default(),
        );

        assert_eq!(placed.unplaced.len(), 1, "{:?}", placed.unplaced);
        let xs: Vec<i32> = placed
            .elements
            .iter()
            .map(|e| e.geometry(1.0.into()).loc.x)
            .collect();
        assert_eq!(xs, [20], "the other window is still drawn");
    }

    /// Judgment-log 136 (J-10223, J-10230, J-10231, J-10234, J-10235; J-9087, J-8312): which
    /// windows' glasses the scene draws, and under which map of fx's. Where they lie with no
    /// visual; under the bent layer of a squeeze, with no map (not while a user's shader draws
    /// the mesh); mapped with the window under its tints' map (the rest frame's corners onto
    /// the drawn frame's) at its alpha while fx draws it scaled and moved, opaque, faded or in
    /// a crossfade, a declared shader of the mesh's kind drawing its plane the built-in way.
    /// Not while fx turns it or a user's shader draws its plane; unseen (an alpha of 0), the
    /// map is told at 0 and no glass is drawn.
    #[test]
    fn how_the_scene_draws_a_windows_glasses() {
        use crate::fx::{ShaderDrawn, ShaderLook, Squeeze, VisualState};
        use koke_geom::Rect;
        use koke_render::{UserDrawKey, UserVertex, ops::UserValues};
        let shader = |vertex: UserVertex| ShaderLook {
            key: [9; 32],
            effect: 1,
            values: Vec::new(),
            time: 0.25,
            second: None,
            drawn: Some(ShaderDrawn {
                pipeline: UserDrawKey {
                    shader: [9; 32],
                    vertex,
                },
                values: UserValues::packed(&[], &[], vertex).expect("no values"),
            }),
        };
        let (_fixture, _client, windows) = mapped_windows(1);
        let out = frame(180);
        let rest = Rect::new(
            Point::new(100.0, 80.0),
            Size::new(200.0, 150.0).expect("a size"),
        )
        .expect("a frame");
        let drawn = Rect::new(
            Point::new(115.0 + 30.0, 91.25 - 20.0),
            Size::new(170.0, 127.5).expect("a size"),
        )
        .expect("a frame");
        let at_rest = VisualState::identity(rest);
        let scaled = VisualState {
            drawn,
            ..at_rest.clone()
        };
        let squeezed = VisualState {
            squeeze: Some(Squeeze { into: rest, t: 0.5 }),
            ..at_rest.clone()
        };
        let cases: Vec<(&str, Option<VisualState>, bool, bool)> = vec![
            ("lying", None, true, false),
            ("squeezed", Some(squeezed.clone()), true, false),
            (
                "squeezed, its mesh shaded",
                Some(VisualState {
                    shader: Some(shader(UserVertex::Mesh)),
                    ..squeezed
                }),
                false,
                false,
            ),
            ("scaled and moved", Some(scaled.clone()), true, true),
            (
                "a mesh's shader on its plane",
                Some(VisualState {
                    shader: Some(shader(UserVertex::Mesh)),
                    ..scaled.clone()
                }),
                true,
                true,
            ),
            (
                "turned",
                Some(VisualState {
                    rotation: 0.3,
                    ..at_rest.clone()
                }),
                false,
                false,
            ),
            (
                "tilted",
                Some(VisualState {
                    tilt: crate::fx::Tilt::default().rotated(0.4, 0.1),
                    ..at_rest.clone()
                }),
                false,
                false,
            ),
            (
                "its plane shaded",
                Some(VisualState {
                    shader: Some(shader(UserVertex::Plane)),
                    ..scaled.clone()
                }),
                false,
                false,
            ),
            (
                "unseen",
                Some(VisualState {
                    alpha: 0.0,
                    ..scaled.clone()
                }),
                false,
                true,
            ),
            (
                "faded",
                Some(VisualState {
                    alpha: 0.5,
                    ..scaled.clone()
                }),
                true,
                true,
            ),
            (
                "in a crossfade",
                Some(VisualState {
                    crossfade: Some(0.5),
                    alpha: 0.75,
                    ..scaled.clone()
                }),
                true,
                true,
            ),
        ];
        for (what, visual, drawn_glass, mapped) in cases {
            let w = SceneWindow {
                window: windows[0].clone(),
                loc: rest.origin(),
                decoration: None,
                visual: visual.clone(),
                layer: None,
                crossfade: None,
            };
            assert_eq!(w.glass_is_drawn(), drawn_glass, "{what}: drawn");
            let map = w.glass_map(&out);
            assert_eq!(map.is_some(), mapped, "{what}: mapped {map:?}");
            let (Some(map), Some(visual)) = (map, visual) else {
                continue;
            };
            assert_eq!(map.map, super::effect_map(&out, &visual), "{what}");
            assert_eq!(map.alpha, visual.alpha as f32, "{what}");
            let k = 1.5;
            for (from, to) in [
                ((rest.left(), rest.top()), (drawn.left(), drawn.top())),
                (
                    (rest.right(), rest.bottom()),
                    (drawn.right(), drawn.bottom()),
                ),
            ] {
                let p = map.map.map(Point::new(from.0 * k, from.1 * k));
                assert!(
                    (p.x() - to.0 * k).abs() < 1e-9 && (p.y() - to.1 * k).abs() < 1e-9,
                    "{what}: {from:?} goes to {p:?}, not {to:?}"
                );
            }
        }
    }
}

#[cfg(test)]
mod commit_tests;
#[cfg(all(test, feature = "testkit"))]
mod scanout_tests;

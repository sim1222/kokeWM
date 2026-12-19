// SPDX-License-Identifier: GPL-3.0-or-later
//! One output's planes as the app drives them (m5a-plan D3; ADR-028 decisions 3, 7, 10 and
//! 12): the wish for each frame, the client buffers the planes took, and the path the frames
//! took.
//!
//! - The wish ([`OutputPlanes::wish`]): the facts of the output (its encode, depth,
//!   transform, the captures riding on its frames, the lock, its chain's cursor plane and the
//!   rest from it: [`output_facts`]) and of the frame's scene (`SceneSnapshot::scanout_facts`:
//!   the primary candidate, the overlay candidates whose buffers come at a video's rate,
//!   `app::content_rate`, each with whether its buffer may bypass composition,
//!   `app::color::scanout_eligibility`, and the cursor's facts with the policy's cursor on
//!   the output, `app::cursor::facts`) go to
//!   the plane policy (`output::planes::decide`); the frame is drawn with the flags it
//!   wishes, and the candidates it tries are offered to the planes (`SceneSnapshot::scanout`,
//!   their elements the only `Kind::ScanoutCandidate`s).
//! - The holds ([`ScanoutHolds`]): what a queued frame's planes took is held from the queue,
//!   through its flip, until a later frame's flip or a turn-off retires it
//!   ([`OutputPlanes::queued`], [`OutputPlanes::flipped`], ...). The caller tells every
//!   event of the output's flips.
//! - The path: a queued frame whose planes took another path than the frame before (a
//!   client buffer on the primary plane or none, other overlays, an overlay that moved or
//!   shrank) leaves the output's persistent scene stale where the planes showed it, so the
//!   caller invalidates the render state before the next frame (`InvalidateReason::PlanePath`,
//!   m5a-plan 4.12). The next frame redraws it in full; under an opaque client buffer on an
//!   overlay, Smithay's stand-in clears it then (kokeWM's Smithay patch 17, judgment-log
//!   143.3), so that the frame repairs the scene while the overlay stays.
//! - The feedback: the candidates the frame was judged with and whether it was drawn
//!   allowing their planes ([`OutputPlanes::judged`]) are what each surface's dmabuf feedback
//!   follows (`app::dmabuf::OutputFeedback`).
//! - The stats: what a queued frame's planes took, with the overlay candidates offered and
//!   the cursor's reason ([`OutputPlanes::stats_line`], m5a-s9 3.3).
//!
//! The wish is never read as what the planes took: holds, the path, `ZERO_COPY` and the
//! dmabuf feedback read the frame's [`PlaneOutcome`].

use koke_color::EncodePlan;
use koke_geom::{OutputFrame, OutputPhysical, Size, Transform};
use koke_resource::census::Census;
use koke_time::MonoTime;
use smithay::backend::renderer::element::Id;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Physical, Rectangle};

use super::color::scanout_eligibility_for;
use super::content_rate::looks_like_video;
use super::cursor::facts::scene_cursor_facts;
use super::scanout_holds::{ScanoutHolds, ScanoutPlane};
use super::stats::{CursorLine, PlaneLine};
use crate::config::Config;
use crate::elements::scene::{ScanoutTarget, SceneSnapshot};
use crate::output::capture::CaptureEncode;
use crate::output::drm::ScanoutDepth;
use crate::output::planes::{
    Candidate, Capture, CursorMisfit, CursorPath, CursorReason, CursorWish, Depth, EncodeFacts,
    OutputFacts, PlaneSettings, decide,
};
use crate::output::{
    CursorOutcome, ElementOutcome, FrameId, NotTakenAt, PlaneFlags, PlaneOutcome, PrimaryOutcome,
};

/// The switches of the default configuration (`plane_settings(&Config::default())`): every
/// plane the policy allows is tried.
const DEFAULT_SETTINGS: PlaneSettings = PlaneSettings {
    direct: true,
    overlay: true,
    rgb10: false,
    hdr10: false,
    cursor_plane: true,
    hdr_cursor_plane: false,
};

/// The switches of the planes `config` sets (`[scanout]`, `[cursor]`; m5a-plan 3 の 4).
/// The TTY's `drive_for` sets them on each frame's output facts.
pub(crate) fn plane_settings(config: &Config) -> PlaneSettings {
    PlaneSettings {
        direct: config.scanout.direct,
        overlay: config.scanout.overlay,
        rgb10: config.scanout.rgb10,
        hdr10: config.scanout.hdr10,
        cursor_plane: config.cursor.plane,
        hdr_cursor_plane: config.cursor.hdr_plane,
    }
}

/// What the plane policy reads of an output whose scanout buffers are of `depth`, encoded
/// with `encode`, turned by `transform`, with `capture` riding on its frames, while the
/// session is `locked` or not, whose chain's cursor plane shows images of `cursor_plane` at
/// most (`None`: it has none), and that rests from offering the cursor to it after it failed
/// at `cursor_rest` (the render state's `cursor_rest`, m5a-tables 2.1 row 7). Its switches
/// are the default configuration's: the caller sets the running configuration's
/// ([`plane_settings`]); and it shows no capture indicator: the caller sets whether the
/// frame's scene shows it (`SceneSnapshot::indicator`).
pub(crate) fn output_facts(
    encode: &EncodePlan,
    depth: ScanoutDepth,
    transform: Transform,
    capture: Capture,
    locked: bool,
    cursor_plane: Option<Size<i32, OutputPhysical>>,
    cursor_rest: Option<NotTakenAt>,
) -> OutputFacts {
    OutputFacts {
        encode: EncodeFacts::of(encode),
        depth: match depth {
            ScanoutDepth::Bits8 => Depth::Bits8,
            ScanoutDepth::Bits10 => Depth::Bits10,
        },
        transform,
        capture,
        indicator: false,
        locked,
        cursor_plane,
        cursor_plane_hdr_verified: false,
        cursor_rest,
        cursor_throttled: false,
        settings: DEFAULT_SETTINGS,
    }
}

/// The captures riding on a frame as the plane policy sees them: none, frames that show no
/// cursor, or a frame that embeds it.
pub(crate) fn riding(captures: &[CaptureEncode]) -> Capture {
    if captures.iter().any(|c| c.cursor) {
        Capture::Embedded
    } else if captures.is_empty() {
        Capture::None
    } else {
        Capture::NoCursor
    }
}

/// The stronger of two captures' stops: an embedded cursor over frames without one over
/// none.
pub(crate) fn either(a: Capture, b: Capture) -> Capture {
    let rank = |c: Capture| match c {
        Capture::None => 0,
        Capture::NoCursor => 1,
        Capture::Embedded => 2,
    };
    if rank(a) >= rank(b) { a } else { b }
}

/// The elements a frame's planes scanned out directly (`ZERO_COPY` in their surfaces'
/// presentation feedback, ADR-028 decision 13).
pub(crate) fn zero_copy(planes: &PlaneOutcome) -> impl Iterator<Item = &Id> {
    planes
        .elements
        .iter()
        .filter(|(_, outcome)| **outcome == ElementOutcome::ZeroCopy)
        .map(|(id, _)| id)
}

/// The path a frame's planes took for client buffers: the element scanned out on the primary
/// plane, if any, and those on overlay planes, front to back, each where it showed if it was
/// an overlay candidate (m5a-plan 4.12: an overlay that moves or shrinks takes another path).
/// A new buffer of the same element in the same place is the same path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct TakenPath {
    primary: Option<Id>,
    overlays: Vec<(Id, Option<Rectangle<i32, Physical>>)>,
}

/// A surface the plane policy judged for a frame (its primary candidate, or an overlay
/// candidate), the policy's verdict on it, the plane it was judged for, and whether the frame
/// was drawn allowing that plane (its presenter composites a frame whatever the wish after a
/// device rebuild): what its dmabuf feedback follows (m5a-tables 3.4).
#[derive(Copy, Clone, Debug, PartialEq)]
pub(crate) struct Judged<'a> {
    pub(crate) surface: &'a WlSurface,
    pub(crate) verdict: Candidate,
    pub(crate) plane: ScanoutPlane,
    pub(crate) plane_allowed: bool,
}

/// A candidate of the last wish: its surface, the verdict, the plane it was judged for, and
/// where an overlay candidate shows.
#[derive(Clone, Debug)]
struct Considered {
    surface: WlSurface,
    verdict: Candidate,
    plane: ScanoutPlane,
    place: Option<Rectangle<i32, Physical>>,
}

/// One output's planes: its holds, the path its last queued frame took, and the candidates
/// of the frame drawn last.
#[derive(Debug)]
pub(crate) struct OutputPlanes {
    holds: ScanoutHolds,
    taken: TakenPath,
    /// The last wish's primary candidate, then its overlay candidates, with the verdicts.
    considered: Vec<Considered>,
    /// The last wish's cursor.
    cursor: Option<CursorWish>,
    fullscreen_block: Option<&'static str>,
    hdr_cursor: super::cursor::hdr::HdrCursor,
}

impl OutputPlanes {
    /// No holds yet (counted in `census`), the frames composited so far.
    pub(crate) fn new(census: &Census) -> Self {
        Self {
            holds: ScanoutHolds::new(census),
            taken: TakenPath::default(),
            considered: Vec::new(),
            cursor: None,
            fullscreen_block: Some("no_fullscreen"),
            hdr_cursor: Default::default(),
        }
    }

    /// The planes the next frame of `scene` on `out` may use at `now`, on an output of
    /// `output`: the plane policy's wish from the facts of the output and of the scene's
    /// frame, its cursor's among them (`app::cursor::facts`) and its overlay candidates the
    /// surfaces whose buffers came at a video's rate in the second up to `now`
    /// (`app::content_rate`). The candidates the wish tries are offered to the planes
    /// (`scene.scanout`). The scene excludes rounded client trees before either plane sees
    /// the candidates.
    pub(crate) fn wish(
        &mut self,
        output: &OutputFacts,
        color: &koke_color::OutputColor,
        scene: &mut SceneSnapshot,
        out: &OutputFrame,
        now: MonoTime,
    ) -> PlaneFlags {
        use koke_color::{OutputColor, ScanoutTarget as Target};
        let with_controls;
        let output = if scene.scanout_panels.is_empty() {
            output
        } else {
            // A client-provided hardware cursor could obscure the consent dialog.
            with_controls = OutputFacts {
                indicator: true,
                cursor_plane: None,
                ..output.clone()
            };
            &with_controls
        };
        let target = match (output.depth, *color) {
            (Depth::Bits10, OutputColor::Sdr) if output.encode.code_values_pass_through => {
                Target::Sdr10
            }
            (
                Depth::Bits10,
                OutputColor::Hdr10 {
                    reference_white,
                    display,
                },
            ) if output.encode.pq => Target::Hdr10 {
                reference_white,
                display,
            },
            _ => Target::Sdr8,
        };
        let cursor = scene_cursor_facts(scene, out.scale());
        let eligible = |states: &smithay::wayland::compositor::SurfaceData, format| {
            if output.depth == Depth::Bits10 && target == Target::Sdr8 {
                return koke_color::ScanoutEligibility::Ineligible(
                    koke_color::ScanoutBlock::OutputEncode,
                );
            }
            scanout_eligibility_for(states, format, target)
        };
        let mut facts = if output.depth == Depth::Bits10 {
            scene.primary_scanout_facts(out, cursor, &eligible)
        } else {
            scene.scanout_facts(
                out,
                cursor,
                &|surface| looks_like_video(surface, now),
                &eligible,
            )
        };
        scene.hdr_cursor = None;
        if crate::output::planes::can_prepare_hdr_cursor(output, &facts.frame)
            && let Some(image) = &scene.cursor
            && let Some(memory) = self.hdr_cursor.prepare(image, &color.encode_plan())
        {
            use crate::output::planes::CursorFacts;
            scene.hdr_cursor = Some(memory);
            match &mut facts.frame.cursor {
                CursorFacts::Theme { binary_alpha, .. }
                | CursorFacts::Surface { binary_alpha, .. } => *binary_alpha = true,
                _ => {}
            }
        }
        self.fullscreen_block = match facts.frame.primary_candidate {
            _ if output.locked => Some("session_locked"),
            _ if output.indicator => Some("indicator"),
            None => facts.primary_block,
            Some(source) if source.lock_surface => Some("session_locked"),
            Some(source) if !source.visual_identity => Some("window_effect"),
            Some(source) if source.uses_layer => Some("window_layer"),
            Some(_) => None,
        };
        let wish = decide(output, &facts.frame);
        let primary =
            facts
                .primary
                .zip(wish.scanout.primary_candidate)
                .map(|(surface, verdict)| Considered {
                    surface,
                    verdict,
                    plane: ScanoutPlane::Primary,
                    place: None,
                });
        let overlays = facts
            .overlays
            .into_iter()
            .zip(wish.scanout.overlay_candidates)
            .map(|(candidate, verdict)| Considered {
                surface: candidate.surface,
                verdict,
                plane: ScanoutPlane::Overlay,
                place: Some(candidate.place),
            });
        self.considered = primary.into_iter().chain(overlays).collect();
        self.cursor = Some(wish.cursor);
        scene.scanout = ScanoutTarget::of(
            self.considered
                .iter()
                .filter(|c| c.verdict == Candidate::Try)
                .map(|c| c.surface.clone()),
        );
        wish.flags
    }

    /// The opaque surface covering the output, including when composited.
    pub(super) fn fullscreen_source(
        &self,
        output: crate::input::OutputId,
    ) -> Result<&WlSurface, &'static str> {
        if let Some(reason) = self.fullscreen_block {
            return Err(reason);
        }
        let candidate = self
            .considered
            .first()
            .filter(|c| c.plane == ScanoutPlane::Primary)
            .ok_or("missing_surface")?;
        match super::State::primary_output(&candidate.surface) {
            None => Err("no_primary_output"),
            Some(id) if id != output => Err("wrong_output"),
            Some(_) => Ok(&candidate.surface),
        }
    }

    /// The candidates of the frame drawn last, judged for the planes of `planes`, its
    /// outcome (the dmabuf feedback's choice, m5a-tables 3.4): the primary candidate first.
    pub(crate) fn judged<'a>(&'a self, planes: &PlaneOutcome) -> Vec<Judged<'a>> {
        self.considered
            .iter()
            .map(|c| Judged {
                surface: &c.surface,
                verdict: c.verdict,
                plane: c.plane,
                plane_allowed: match c.plane {
                    ScanoutPlane::Primary => planes.allowed.primary,
                    ScanoutPlane::Overlay => planes.allowed.overlay,
                },
            })
            .collect()
    }

    /// What the planes of the frame drawn last from the last wish took, `planes`, as its stats
    /// line tells it: the primary plane's path, the client buffers on overlay planes and the
    /// overlay candidates the frame offered them, and where its cursor showed.
    pub(crate) fn stats_line(&self, planes: &PlaneOutcome) -> PlaneLine {
        let offered = if planes.allowed.overlay {
            self.considered
                .iter()
                .filter(|c| c.plane == ScanoutPlane::Overlay && c.verdict == Candidate::Try)
                .count()
        } else {
            0
        };
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        let cursor = match planes.cursor {
            CursorOutcome::OnPlane | CursorOutcome::OnOverlay => CursorLine::Plane,
            CursorOutcome::NotTaken(at) => CursorLine::NotTaken(not_taken_name(at)),
            CursorOutcome::Composited => CursorLine::Composited("NotAllowed"),
            CursorOutcome::NotOffered => match self.cursor {
                Some(CursorWish {
                    path: CursorPath::Composited,
                    reason,
                }) => CursorLine::Composited(cursor_reason_name(reason)),
                Some(CursorWish {
                    path: CursorPath::Hidden | CursorPath::Plane,
                    ..
                })
                | None => CursorLine::Hidden,
            },
        };
        PlaneLine {
            primary_scanout: matches!(planes.primary, PrimaryOutcome::Scanout(_)),
            overlays: (count(planes.overlays.len()), count(offered)),
            cursor,
        }
    }

    /// Where the last wish's overlay candidate of element `id` shows, if it is one.
    fn place_of(&self, id: &Id) -> Option<Rectangle<i32, Physical>> {
        self.considered
            .iter()
            .find(|c| Id::from_wayland_resource(&c.surface) == *id)
            .and_then(|c| c.place)
    }

    /// The path `planes` took (the outcome of the frame drawn from the last wish).
    fn path_of(&self, planes: &PlaneOutcome) -> TakenPath {
        TakenPath {
            primary: match &planes.primary {
                PrimaryOutcome::Composited => None,
                PrimaryOutcome::Scanout(scanned) => Some(scanned.id.clone()),
            },
            overlays: planes
                .overlays
                .iter()
                .map(|s| (s.id.clone(), self.place_of(&s.id)))
                .collect(),
        }
    }

    /// The frame drawn last was queued as `frame`, its planes `planes`: the client buffers
    /// they scan out are held until evidence retires them (H-E1, H-E2). True if its planes
    /// took another path than the frame queued before: the caller invalidates the output's
    /// render state (`InvalidateReason::PlanePath`).
    pub(crate) fn queued(&mut self, frame: FrameId, planes: &PlaneOutcome) -> bool {
        let primary = match &planes.primary {
            PrimaryOutcome::Composited => None,
            PrimaryOutcome::Scanout(scanned) => {
                Some((ScanoutPlane::Primary, scanned.buffer.clone()))
            }
        };
        let overlays = planes
            .overlays
            .iter()
            .map(|scanned| (ScanoutPlane::Overlay, scanned.buffer.clone()));
        self.holds
            .drawn(primary.into_iter().chain(overlays).collect());
        self.holds.queued(frame);
        let taken = self.path_of(planes);
        let changed = taken != self.taken;
        self.taken = taken;
        changed
    }

    /// The frame drawn last did not reach KMS (its queue was refused, or nothing changed):
    /// H-E3.
    pub(crate) fn not_queued(&mut self) {
        self.holds.not_queued();
    }

    /// The flip of `frame` was seen (H-E4, H-E5, H-E13; another frame's changes nothing).
    pub(crate) fn flipped(&mut self, frame: FrameId) {
        self.holds.flipped(frame);
    }

    /// The flip awaited was abandoned after a wake (H-E7).
    pub(crate) fn flip_abandoned(&mut self) {
        self.holds.flip_abandoned();
    }

    /// A commit turned the output's CRTC off (DPMS, H-E8; the output let go, H-E9), or set
    /// it anew after a refused turn-off (H-E11): every hold retires, and the next frame
    /// starts a path anew.
    pub(crate) fn disabled(&mut self) {
        self.holds.disabled();
        self.taken = TakenPath::default();
    }

    /// The commit that would have turned the output's CRTC off was refused, or not made
    /// (H-E10): what may still show stays held until [`Self::disabled`].
    pub(crate) fn disable_unproven(&mut self) {
        self.holds.disable_unproven();
        self.taken = TakenPath::default();
    }

    /// True if the planes hold no client buffer.
    pub(crate) fn holds_nothing(&self) -> bool {
        self.holds.is_empty()
    }

    /// The output's holds.
    #[cfg(test)]
    pub(crate) fn holds(&self) -> &ScanoutHolds {
        &self.holds
    }
}

/// The name of a reason the cursor takes its path (m5a-tables 2.1 and 2.2), as the stats
/// tell it.
fn cursor_reason_name(reason: CursorReason) -> &'static str {
    match reason {
        CursorReason::Hidden => "Hidden",
        CursorReason::Disabled => "Disabled",
        CursorReason::EmbeddedCapture => "EmbeddedCapture",
        CursorReason::Decorated => "Decorated",
        CursorReason::HdrOutput => "HdrOutput",
        CursorReason::HdrPlaneUnverified => "HdrPlaneUnverified",
        CursorReason::Transform => "Transform",
        CursorReason::NoPlane => "NoPlane",
        CursorReason::Resting(_) => "Resting",
        CursorReason::Misfit(misfit) => match misfit {
            CursorMisfit::SurfaceTree => "MisfitSurfaceTree",
            CursorMisfit::Dmabuf => "MisfitDmabuf",
            CursorMisfit::Format => "MisfitFormat",
            CursorMisfit::Ineligible(_) => "MisfitColor",
            CursorMisfit::FractionalAlpha => "MisfitFractionalAlpha",
            CursorMisfit::Scaled => "MisfitScaled",
            CursorMisfit::TooLarge => "MisfitTooLarge",
        },
        CursorReason::Effect => "Effect",
        CursorReason::Plane => "Plane",
    }
}

/// The name of the point where the cursor plane did not take a cursor (m5a-tables 2.3), as
/// the stats tell it.
fn not_taken_name(at: NotTakenAt) -> &'static str {
    match at {
        NotTakenAt::Claim => "Claim",
        NotTakenAt::Allocate => "Allocate",
        NotTakenAt::Export => "Export",
        NotTakenAt::Copy => "Copy",
        NotTakenAt::Test => "Test",
        NotTakenAt::Unknown => "Unknown",
    }
}

#[cfg(all(test, feature = "testkit"))]
mod tests;

// SPDX-License-Identifier: GPL-3.0-or-later
//! L2 of the planes' wiring (m5a-plan D3, m5a-tables 3.3): a fullscreen client's dmabuf goes
//! from the scene through the plane policy and a real render state on the fake chain to the
//! primary plane; what the planes took is held until a later flip, and a change of the path
//! invalidates the render state. The wish follows the output's captures, lock, color and
//! depth and the window's effects and layer.

use std::os::fd::OwnedFd;

use koke_color::{DisplayLuminance, Nits, OutputColor, ScanoutBlock};
use koke_geom::{OutputFrame, Point, Rect, Scale120, Size, Transform};
use koke_resource::census::Census;
use koke_time::{Clock as _, MonoTime};
use smithay::backend::allocator::format::FormatSet;
use smithay::backend::allocator::{Format, Fourcc, Modifier};
use smithay::backend::renderer::ImportMem as _;
use smithay::backend::renderer::element::Id;
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use wayland_protocols::wp::color_management::v1::client::wp_color_manager_v1::{
    Primaries, TransferFunction,
};

use super::{OutputPlanes, either, output_facts, plane_settings, riding, zero_copy};
use crate::app::census_keys::SCANOUT_HOLDS;
use crate::app::clock::MonotonicClock;
use crate::app::color::surface_color_plan;
use crate::app::dmabuf::OutputFeedback;
use crate::app::present_failures::{FailureRun, Verdict};
use crate::app::scanout_holds::HoldState;
use crate::app::stats::{CursorLine, PlaneLine};
use crate::config::{Config, parse};
use crate::elements::effect::BackdropEffect;
use crate::elements::scene::{
    OverlayKey, SceneAnnotations, SceneBackdrop, SceneCover, SceneFade, SceneLock, SceneMark,
    SceneOverlay, SceneSnapshot, SceneSolid, SceneWindowLayer,
};
use crate::fx::VisualState;
use crate::output::capture::{
    CaptureDest, CaptureEncode, CaptureImageKey, CaptureReceipt, HostFormat, HostPixels, Receipt,
    capture_ticket,
};
use crate::output::drm::{DrmPresenter, ScanoutDepth};
use crate::output::planes::{Candidate, CandidateReason, Capture, OutputFacts, PlaneSettings};
use crate::output::render_state::FrameOutcome;
use crate::output::{
    CursorOutcome, ElementOutcome, EncodePlan, FrameId, OutputPresenter as _, OutputRenderState,
    PlaneFlags, PlaneOutcome, PresentError, PrimaryOutcome,
};
use crate::testkit::client::{
    ClientBuffer, ClientColorManager, ClientImageDescription, ClientSubsurface, ClientToplevel,
    DmabufCreate, DmabufSpec, DmabufSpecPlane, ParamsRequest, TestClient,
};
use crate::testkit::fake_cursor::FakeCursorTheme;
use crate::testkit::fake_scanout::{DrawFailure, FakePlanes, FakeScanout};
use crate::testkit::fake_scene::FakeOutputScene;
use crate::testkit::fixture::Fixture;
use crate::testkit::memfd::MemfdAllocator;
use crate::testkit::recording::{RecordedOp, RecordingRenderer};
use crate::testkit::tty_journal::{DeviceState, TtyJournal};

/// The test client's buffers are 64x48: the output is too, so that a fullscreen window's
/// buffer covers it.
const W: i32 = 64;
const H: i32 = 48;

/// The largest cursor the fake cursor planes take (A770's, `drm_info`).
const CURSOR_PLANE: i32 = 256;

/// The buffers a video subsurface commits to look like video (`app::content_rate`).
const VIDEO_FRAMES: usize = 24;

/// The device of the output's primary plane (`card0`).
fn card() -> u64 {
    rustix::fs::makedev(226, 0)
}

/// What the output's primary plane takes: XRGB8888, LINEAR.
fn plane_formats() -> FormatSet {
    FormatSet::from_iter([Format {
        code: Fourcc::Xrgb8888,
        modifier: Modifier::Linear,
    }])
}

type Render = OutputRenderState<FakeOutputScene, DrmPresenter<FakeScanout<MemfdAllocator>>>;

fn now() -> MonoTime {
    MonotonicClock.now()
}

fn sdr() -> EncodePlan {
    OutputColor::Sdr.encode_plan()
}

fn pq() -> EncodePlan {
    hdr_color().encode_plan()
}
fn hdr_color() -> OutputColor {
    let nits = |v| Nits::new(v).expect("a luminance");
    OutputColor::Hdr10 {
        reference_white: nits(203.0),
        display: DisplayLuminance {
            peak: nits(1107.1),
            max_frame_average: nits(972.2),
            min: nits(0.1064),
        },
    }
}

/// A dmabuf plane whose implicit fence has signaled.
fn signaled_plane() -> OwnedFd {
    let (read, write): (OwnedFd, OwnedFd) = rustix::pipe::pipe().expect("a pipe");
    rustix::io::write(&write, b"x").expect("the fence signals");
    read
}

fn output() -> Output {
    let output = Output::new(
        "planes-test".into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "kokeWM".into(),
            model: "test".into(),
            serial_number: String::new(),
        },
    );
    output.change_current_state(
        Some(Mode {
            size: (W, H).into(),
            refresh: 60_000,
        }),
        None,
        None,
        None,
    );
    output
}

/// The rig's output: its window's buffer's size at the origin.
fn output_frame() -> OutputFrame {
    OutputFrame::new(
        Point::new(0, 0),
        Size::new(W, H).expect("a size"),
        Scale120::ONE,
        Transform::Normal,
    )
    .expect("an output frame")
}

/// A render state of [`output_frame`] presenting on a fake chain whose CRTC has `planes`; a
/// cursor plane copies the cursor as Smithay does without `renderer_pixman`, images of
/// [`CURSOR_PLANE`] at most.
fn fake_render(planes: FakePlanes) -> Render {
    OutputRenderState::new(
        output(),
        output_frame(),
        FakeOutputScene::new(Size::new(W, H).expect("a size")),
        |output| {
            let mut chain = FakeScanout::new(
                output,
                MemfdAllocator::new(),
                FormatSet::from_iter([
                    Format {
                        code: Fourcc::Xrgb2101010,
                        modifier: Modifier::Linear,
                    },
                    Format {
                        code: Fourcc::Xrgb8888,
                        modifier: Modifier::Linear,
                    },
                ]),
                TtyJournal::new(),
                DeviceState::new(),
            );
            chain.set_planes(planes);
            if planes.cursor {
                chain.copy_cursor_like_smithay((CURSOR_PLANE, CURSOR_PLANE).into());
            }
            DrmPresenter::new(chain)
        },
    )
}

/// A fixture client's fullscreen window of a dmabuf, an output of its buffer's size
/// presenting on a fake chain whose primary plane takes client buffers, and its planes.
struct Rig {
    fixture: Fixture,
    client: TestClient,
    toplevel: ClientToplevel,
    /// The dmabuf the window's surface shows last.
    buffer: ClientBuffer,
    render: Render,
    renderer: RecordingRenderer,
    planes: OutputPlanes,
    census: Census,
    frame: OutputFrame,
    /// Whether the frames show the pointer's cursor (else the scene drops it).
    show_cursor: bool,
    deep: Option<OutputColor>,
    immediate: Option<crate::app::immediate::Immediate>,
    /// The output's dmabuf feedback, once the client asked for its window's
    /// ([`Self::feed`]): it follows each queued frame as the TTY's heads make it.
    feedback: Option<OutputFeedback>,
}

impl Rig {
    /// The rig whose chain's primary plane takes client buffers, and no other plane.
    fn new() -> Self {
        Self::with_planes(FakePlanes {
            primary: true,
            overlays: 0,
            cursor: false,
        })
    }

    /// The rig whose chain has `planes` ([`fake_render`]).
    fn with_planes(planes: FakePlanes) -> Self {
        let mut fixture = Fixture::new().expect("a fixture");
        // The 8-bit RGB formats and two that no plane may scan out (m5a-tables 1.3 row 4).
        let main_device = fixture.dmabuf_main_device();
        let formats = FormatSet::from_iter(
            [
                Fourcc::Xrgb8888,
                Fourcc::Argb8888,
                Fourcc::Xrgb2101010,
                Fourcc::Argb2101010,
                Fourcc::Nv12,
            ]
            .map(|code| Format {
                code,
                modifier: Modifier::Linear,
            })
            .into_iter()
            .chain([Format {
                code: Fourcc::Xrgb2101010,
                modifier: Modifier::I915_x_tiled,
            }]),
        );
        fixture
            .state_mut()
            .advertise_dmabuf(main_device, &formats)
            .expect("the dmabuf global");
        let mut client = fixture.connect().expect("a client");
        let toplevel = client.create_toplevel().expect("a toplevel");
        client.set_fullscreen(toplevel).expect("fullscreen");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        let buffer = client
            .create_dmabuf(signaled_plane(), DmabufCreate::Immediate)
            .expect("a dmabuf");
        client
            .ack_configure_and_attach_buffer(toplevel, buffer)
            .expect("the buffer commit");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        fixture.settle(&mut [&mut client]).expect("settled");
        let frame = output_frame();
        let census = Census::default();
        Self {
            fixture,
            client,
            toplevel,
            buffer,
            render: fake_render(planes),
            renderer: RecordingRenderer::new(),
            planes: OutputPlanes::new(&census),
            census,
            frame,
            show_cursor: false,
            deep: None,
            immediate: None,
            feedback: None,
        }
    }

    /// The client asks for its window's dmabuf feedback, and the output gives the feedback
    /// of a primary plane that takes [`plane_formats`] on [`CARD`].
    fn feed(&mut self) {
        self.client
            .request_surface_dmabuf_feedback(self.toplevel)
            .expect("the surface's feedback");
        self.settle();
        let main_device = self.fixture.dmabuf_main_device();
        let render =
            FormatSet::from_iter([Fourcc::Xrgb8888, Fourcc::Argb8888].map(|code| Format {
                code,
                modifier: Modifier::Linear,
            }));
        self.feedback = Some(
            OutputFeedback::new(main_device, &render, card(), &plane_formats())
                .expect("the feedbacks"),
        );
    }

    /// How many feedbacks the client's window got, and whether the last one leads with a
    /// scanout tranche.
    fn feedbacks(&self) -> (usize, bool) {
        let scanout = self
            .client
            .surface_dmabuf_feedback(self.toplevel)
            .and_then(|report| report.tranches.first())
            .is_some_and(|tranche| tranche.scanout);
        (self.client.surface_dmabuf_feedbacks(self.toplevel), scanout)
    }

    /// A dmabuf of `fourcc` and `size` (LINEAR, one plane of 4 bytes per pixel).
    fn dmabuf_of(&mut self, fourcc: Fourcc, (w, h): (i32, i32)) -> ClientBuffer {
        self.client
            .create_dmabuf_with(
                DmabufSpec {
                    width: w,
                    height: h,
                    fourcc: fourcc as u32,
                    modifier: 0,
                    planes: vec![DmabufSpecPlane {
                        fd: signaled_plane(),
                        offset: 0,
                        stride: (w * 4).unsigned_abs(),
                    }],
                },
                DmabufCreate::Immediate,
            )
            .expect("a dmabuf")
    }

    /// A subsurface of the window at `at` showing a dmabuf of `fourcc` and `size`, in front
    /// of the window's surface.
    fn subsurface(&mut self, at: (i32, i32), fourcc: Fourcc, size: (i32, i32)) -> ClientSubsurface {
        let subsurface = self
            .client
            .create_subsurface(self.toplevel, at)
            .expect("a subsurface");
        self.client
            .commit(self.toplevel)
            .expect("the parent's commit");
        let buffer = self.dmabuf_of(fourcc, size);
        self.client
            .attach_subsurface_buffer(subsurface, buffer)
            .expect("the subsurface's buffer");
        self.settle();
        subsurface
    }

    /// A video player's layout (mpv's): the window's surface shows an 8-bit buffer with
    /// alpha and no opaque region (no primary candidate), and a subsurface at `at` in front of
    /// it plays a video of `size` ([`Self::play`]).
    fn video(&mut self, at: (i32, i32), size: (i32, i32)) -> ClientSubsurface {
        self.show(Fourcc::Argb8888, (W, H));
        let video = self.subsurface(at, Fourcc::Xrgb8888, size);
        self.play(video, size);
        video
    }

    /// `subsurface` shows [`VIDEO_FRAMES`] new buffers of `size` at once: a video's rate
    /// for the second after. Returns the last one.
    fn play(&mut self, subsurface: ClientSubsurface, size: (i32, i32)) -> ClientBuffer {
        let mut last = None;
        for _ in 0..VIDEO_FRAMES {
            let buffer = self.dmabuf_of(Fourcc::Xrgb8888, size);
            self.client
                .attach_subsurface_buffer(subsurface, buffer)
                .expect("a video frame");
            last = Some(buffer);
        }
        self.settle();
        last.expect("a frame")
    }

    /// The window's surface shows a new dmabuf of `fourcc` and `size`.
    fn show(&mut self, fourcc: Fourcc, size: (i32, i32)) {
        let buffer = self.dmabuf_of(fourcc, size);
        self.client
            .attach_buffer(self.toplevel, buffer)
            .expect("the buffer commit");
        self.buffer = buffer;
        self.settle();
    }

    fn settle(&mut self) {
        self.fixture
            .roundtrip(&mut self.client)
            .expect("a roundtrip");
        self.fixture
            .settle(&mut [&mut self.client])
            .expect("settled");
    }

    /// What the plane policy reads of the SDR 8-bit output with `capture` riding on its
    /// frames, while the session is `locked` or not: its chain's cursor plane and the render
    /// state's rest from it as the TTY's heads give them.
    fn facts(&mut self, capture: Capture, locked: bool) -> OutputFacts {
        let cursor_plane = self.render.presenter_mut().cursor_plane();
        let mut facts = output_facts(
            self.render.encode(),
            self.render.presenter().depth(),
            Transform::Normal,
            capture,
            locked,
            cursor_plane,
            self.render.cursor_rest(),
        );
        if let Some(color) = self.deep {
            facts.settings.rgb10 = color == OutputColor::Sdr;
            facts.settings.hdr10 = color != OutputColor::Sdr;
            facts.settings.hdr_cursor_plane = true;
            facts.cursor_plane_hdr_verified = true;
        }
        facts
    }

    /// The plane policy's wish for `scene` on the SDR 8-bit output without a capture.
    fn wish(&mut self, scene: &mut SceneSnapshot) -> PlaneFlags {
        let facts = self.facts(Capture::None, scene.lock.is_some());
        self.planes
            .wish(&facts, &OutputColor::Sdr, scene, &self.frame, now())
    }

    /// The output's scene, without the pointer's cursor unless the frames show it (a
    /// composited cursor in front of the window keeps it off the primary plane).
    fn scene(&mut self) -> SceneSnapshot {
        let id = self.fixture.output_id();
        let mut scene = self.fixture.state_mut().scene_at(id, now());
        if !self.show_cursor {
            scene.cursor = None;
        }
        scene
    }

    /// The client commits a new dmabuf ([`Self::buffer`]).
    fn commit(&mut self) {
        let buffer = self
            .client
            .create_dmabuf(signaled_plane(), DmabufCreate::Immediate)
            .expect("a dmabuf");
        self.client
            .attach_buffer(self.toplevel, buffer)
            .expect("the buffer commit");
        self.buffer = buffer;
        self.settle();
    }

    /// Whether the compositor released `buffer` since the client last attached it.
    fn released(&mut self, buffer: ClientBuffer) -> bool {
        self.settle();
        self.client.is_dmabuf_released(buffer)
    }

    /// Wishes and presents a frame of the scene with `capture` riding on it, hands what it
    /// took to the planes (invalidating the render state on a new path), and flips it.
    /// Returns the flags, the outcome and whether the path changed.
    fn frame(&mut self, capture: Capture) -> Option<(PlaneFlags, FrameId, PlaneOutcome, bool)> {
        self.frame_with(capture, |_| {})
    }

    /// As [`Self::frame`], of the scene as `edit` changes it.
    fn frame_with(
        &mut self,
        capture: Capture,
        edit: impl FnOnce(&mut SceneSnapshot),
    ) -> Option<(PlaneFlags, FrameId, PlaneOutcome, bool)> {
        self.try_frame_with(capture, edit).expect("presented")
    }

    /// As [`Self::frame`], or the present's error: a failed present took nothing to the
    /// planes, as the TTY's heads hand it.
    fn try_frame(
        &mut self,
        capture: Capture,
    ) -> Result<Option<(PlaneFlags, FrameId, PlaneOutcome, bool)>, PresentError> {
        self.try_frame_with(capture, |_| {})
    }

    /// As [`Self::try_frame`], of the scene as `edit` changes it.
    fn try_frame_with(
        &mut self,
        capture: Capture,
        edit: impl FnOnce(&mut SceneSnapshot),
    ) -> Result<Option<(PlaneFlags, FrameId, PlaneOutcome, bool)>, PresentError> {
        let mut scene = self.scene();
        edit(&mut scene);
        let facts = self.facts(capture, false);
        let flags = self.planes.wish(
            &facts,
            &self.deep.unwrap_or(OutputColor::Sdr),
            &mut scene,
            &self.frame,
            now(),
        );
        if let Some(policy) = self.immediate.as_mut() {
            let decision = policy.observe(
                self.planes.fullscreen_source(self.fixture.output_id()),
                koke_timing::Grid::Fixed {
                    shown: None,
                    refresh: std::time::Duration::from_millis(16),
                },
                crate::config::VrrImmediatePolicy::Never,
                now(),
                |surface| self.fixture.state().forces_tearing(surface),
            );
            self.render.presenter_mut().decide_async_next(decision);
        }
        let presented = match self.render.present(&mut self.renderer, &scene, flags) {
            Ok(presented) => presented,
            Err(failed) => {
                self.planes.not_queued();
                return Err(failed.error);
            }
        };
        Ok(match presented {
            FrameOutcome::Queued { frame, planes, .. } => {
                let changed = self.planes.queued(frame.id, &planes);
                if changed {
                    self.render
                        .invalidate_render_state(crate::output::InvalidateReason::PlanePath);
                }
                if let Some(feedback) = &mut self.feedback {
                    let swapchain = self.render.presenter_mut().swapchain_format();
                    feedback.frame(
                        self.render.output(),
                        &self.planes.judged(&planes),
                        &planes,
                        swapchain,
                    );
                    self.fixture
                        .roundtrip(&mut self.client)
                        .expect("a roundtrip");
                }
                Some((flags, frame.id, planes, changed))
            }
            FrameOutcome::Skipped | FrameOutcome::Captured { .. } => {
                self.planes.not_queued();
                None
            }
        })
    }

    fn flip(&mut self, frame: FrameId) {
        let flipped = self
            .render
            .presenter_mut()
            .flipped()
            .expect("no error")
            .expect("the flip");
        assert_eq!(flipped.frame.id, frame);
        self.planes.flipped(frame);
    }

    fn holds(&self) -> Vec<HoldState> {
        self.planes
            .holds()
            .holds()
            .map(|(_, state, _)| state)
            .collect()
    }

    fn root(&self) -> Id {
        let (_, record) = self.fixture.state().windows().iter().next().expect("one");
        Id::from_wayland_resource(record.window().toplevel().expect("a toplevel").wl_surface())
    }
}

/// m5a-tables 3.3 筋書き (1) and (3): from the composited first frame to the fullscreen
/// client's dmabuf on the primary plane; the frame is no GPU work, its buffer is held from
/// the queue to the flip of the frame that replaces it (the client's next buffer), and only
/// the frame that changed the path invalidates the render state.
#[test]
fn a_fullscreen_dmabuf_is_scanned_out_held_and_retired_by_the_next_flip() {
    let mut rig = Rig::new();
    let root = rig.root();

    let (flags, first, planes, changed) = rig.frame(Capture::None).expect("a frame");
    assert!(flags.primary, "{flags:?}");
    let PrimaryOutcome::Scanout(scanned) = &planes.primary else {
        panic!("the window on the primary plane: {planes:?}");
    };
    assert_eq!(scanned.id, root);
    assert_eq!(zero_copy(&planes).collect::<Vec<_>>(), [&root]);
    assert!(changed, "composited → scanout is a new path");
    assert_eq!(rig.render.scene_mut().invalidations(), 1);
    assert_eq!(rig.holds(), [HoldState::Queued(first)]);
    assert_eq!(rig.census.snapshot().count(SCANOUT_HOLDS), 1);

    rig.flip(first);
    assert_eq!(rig.holds(), [HoldState::OnScreen(first)]);

    rig.commit();
    let (_, second, planes, changed) = rig.frame(Capture::None).expect("a frame");
    assert!(matches!(planes.primary, PrimaryOutcome::Scanout(_)));
    assert!(!changed, "the same element's next buffer is the same path");
    assert_eq!(rig.render.scene_mut().invalidations(), 1);
    assert_eq!(
        rig.holds(),
        [HoldState::OnScreen(first), HoldState::Queued(second)],
        "the buffer on screen stays held until the next flip"
    );
    rig.flip(second);
    assert_eq!(rig.holds(), [HoldState::OnScreen(second)]);
    assert_eq!(rig.census.snapshot().count(SCANOUT_HOLDS), 1);
}

/// 筋書き (2) and (8), m5a-tables 1.2 row 2: a capture riding on the output's frames stops
/// the planes at the next frame, which is composited (a new path: the render state is
/// invalidated) and retires the held buffer at its flip; when it ends, the planes take the
/// buffer again.
#[test]
fn a_capture_composites_the_next_frame_and_its_end_scans_out_again() {
    let mut rig = Rig::new();
    let (_, first, _, _) = rig.frame(Capture::None).expect("a frame");
    rig.flip(first);

    let (flags, captured, planes, changed) = rig.frame(Capture::NoCursor).expect("a frame");
    assert!(!flags.primary && !flags.overlay, "{flags:?}");
    assert_eq!(planes.primary, PrimaryOutcome::Composited);
    assert!(changed);
    assert_eq!(rig.render.scene_mut().invalidations(), 2);
    assert_eq!(rig.holds(), [HoldState::OnScreen(first)]);
    rig.flip(captured);
    assert_eq!(rig.holds(), [], "replaced by the composited frame");
    assert_eq!(rig.census.snapshot().count(SCANOUT_HOLDS), 0);

    let (flags, again, planes, changed) = rig.frame(Capture::None).expect("a frame");
    assert!(flags.primary);
    assert!(matches!(planes.primary, PrimaryOutcome::Scanout(_)));
    assert!(changed);
    assert_eq!(rig.holds(), [HoldState::Queued(again)]);
}

#[test]
fn an_idle_agent_preserves_direct_scanout_and_the_consent_panel_preempts_it() {
    use crate::app::agent::{Decision, Scope};
    let mut rig = Rig::new();
    let peer = rig.fixture.state_mut().agent_connect(77).unwrap();
    let (flags, first, _, _) = rig.frame(Capture::None).unwrap();
    assert!(flags.primary);
    rig.flip(first);
    rig.fixture
        .state_mut()
        .agent_propose(peer, Scope::Desktop)
        .unwrap();
    let (flags, shown, outcome, changed) = rig.frame(Capture::None).unwrap();
    assert!(!flags.primary && !flags.overlay && !flags.cursor);
    assert!(changed);
    assert_eq!(outcome.primary, PrimaryOutcome::Composited);
    rig.flip(shown);
    let s = rig.fixture.state_mut();
    s.agent_decide(s.agent_revision(), Decision::Deny);
    let (flags, _, outcome, changed) = rig.frame(Capture::None).unwrap();
    assert!(flags.primary && changed);
    assert!(matches!(outcome.primary, PrimaryOutcome::Scanout(_)));
}

#[test]
fn agent_ui_composites_only_while_the_panel_is_present() {
    use crate::elements::effect::{Radii, RoundedArea, SdfShape};
    use crate::elements::scanout::ScanoutShapeElement;
    use smithay::backend::renderer::Color32F;

    let mut rig = Rig::with_planes(FakePlanes {
        primary: true,
        overlays: 1,
        cursor: true,
    });
    rig.fixture
        .state_mut()
        .use_cursor_images(Box::new(FakeCursorTheme::with(&["default"])), 24);
    rig.fixture.pointer_at(10.0, 10.0);
    rig.settle();
    rig.show_cursor = true;
    let (flags, first, _, _) = rig.frame(Capture::None).unwrap();
    assert!(flags.cursor && flags.primary);
    rig.flip(first);
    let panel = ScanoutShapeElement::group(vec![SdfShape::Fill {
        area: RoundedArea {
            rect: Rect::from_edges(2., 2., 50., 20.).unwrap(),
            radii: Radii::SQUARE,
        },
        color: Color32F::new(0., 0.5, 0.5, 1.),
    }])
    .unwrap();
    let (flags, shown, outcome, _) = rig
        .frame_with(Capture::None, |scene| {
            scene.scanout_panels.push(panel);
        })
        .unwrap();
    assert!(!flags.primary && !flags.overlay && !flags.cursor);
    assert_eq!(outcome.primary, PrimaryOutcome::Composited);
    assert!(
        rig.renderer
            .frames()
            .last()
            .unwrap()
            .ops
            .iter()
            .any(|op| matches!(op, RecordedOp::Scanout { .. }))
    );
    rig.flip(shown);
    let (flags, _, outcome, _) = rig.frame(Capture::None).unwrap();
    assert!(flags.primary);
    assert!(matches!(outcome.primary, PrimaryOutcome::Scanout(_)));
}

/// H-E7 and H-E8 through the planes: an abandoned flip leaves the held buffer unknown until
/// the next flip retires it, and a turn-off retires every hold (the census back at 0).
#[test]
fn an_abandoned_flip_keeps_the_hold_and_a_turn_off_retires_it() {
    let mut rig = Rig::new();
    let (_, first, _, _) = rig.frame(Capture::None).expect("a frame");
    rig.render
        .presenter_mut()
        .abandon_flip()
        .expect("no error")
        .expect("the flip");
    rig.planes.flip_abandoned();
    assert_eq!(rig.holds(), [HoldState::Unknown(first)]);

    rig.commit();
    let (_, second, _, _) = rig.frame(Capture::None).expect("a frame");
    rig.flip(second);
    assert_eq!(rig.holds(), [HoldState::OnScreen(second)]);

    rig.render.presenter_mut().turn_off().expect("turned off");
    rig.planes.disabled();
    assert_eq!(rig.holds(), []);
    assert_eq!(rig.census.snapshot().count(SCANOUT_HOLDS), 0);
}

/// The wish follows the output (m5a-tables 1.2 rows 2–5): a capture, an HDR encode and
/// 10-bit buffers offer nothing to the planes; an SDR 8-bit output offers the candidate.
#[test]
fn the_output_decides_whether_the_candidate_is_offered() {
    let mut rig = Rig::new();
    let cases = [
        ("plain", sdr(), ScanoutDepth::Bits8, Capture::None, true),
        (
            "capture",
            sdr(),
            ScanoutDepth::Bits8,
            Capture::NoCursor,
            false,
        ),
        (
            "embedded",
            sdr(),
            ScanoutDepth::Bits8,
            Capture::Embedded,
            false,
        ),
        ("hdr", pq(), ScanoutDepth::Bits8, Capture::None, false),
        ("10 bits", sdr(), ScanoutDepth::Bits10, Capture::None, false),
    ];
    for (case, encode, depth, capture, offered) in cases {
        let mut scene = rig.scene();
        let facts = output_facts(
            &encode,
            depth,
            Transform::Normal,
            capture,
            false,
            None,
            None,
        );

        let flags = rig
            .planes
            .wish(&facts, &OutputColor::Sdr, &mut scene, &rig.frame, now());

        assert_eq!(scene.scanout.is_some(), offered, "{case}");
        assert_eq!(flags.primary, offered, "{case}");
        assert!(!flags.cursor, "{case}: the cursor hidden");
    }
}

/// m5a-plan 3 の 4 (J-1742): the configuration's `[scanout] direct`, `[scanout] overlay` and
/// `[cursor] plane` are the switches the plane policy reads; the facts of an output carry
/// the defaults' until the caller sets the configuration's, and a window is not offered
/// while `direct` is off.
#[test]
fn the_configurations_switches_are_the_policys() {
    let settings = |text: &str| plane_settings(&parse(text).expect("a configuration"));
    let on = PlaneSettings {
        direct: true,
        overlay: true,
        rgb10: false,
        hdr10: false,
        cursor_plane: true,
        hdr_cursor_plane: false,
    };
    assert_eq!(settings(""), on);
    assert_eq!(
        settings("[scanout]\ndirect = false\n"),
        PlaneSettings {
            direct: false,
            ..on
        }
    );
    assert_eq!(
        settings("[scanout]\noverlay = false\n"),
        PlaneSettings {
            overlay: false,
            ..on
        }
    );
    assert_eq!(
        settings("[scanout]\nrgb10 = true\nhdr10 = true\n"),
        PlaneSettings {
            rgb10: true,
            hdr10: true,
            ..on
        }
    );
    assert_eq!(
        settings("[cursor]\nplane = false\nhdr_plane = true\n"),
        PlaneSettings {
            cursor_plane: false,
            hdr_cursor_plane: true,
            ..on
        }
    );

    let mut rig = Rig::new();
    let mut facts = output_facts(
        &sdr(),
        ScanoutDepth::Bits8,
        Transform::Normal,
        Capture::None,
        false,
        None,
        None,
    );
    assert_eq!(facts.settings, plane_settings(&Config::default()));
    let mut scene = rig.scene();
    assert!(
        rig.planes
            .wish(&facts, &OutputColor::Sdr, &mut scene, &rig.frame, now())
            .primary
    );
    assert!(scene.scanout.is_some());

    facts.settings = settings("[scanout]\ndirect = false\n");
    let mut scene = rig.scene();
    let flags = rig
        .planes
        .wish(&facts, &OutputColor::Sdr, &mut scene, &rig.frame, now());
    assert!(!flags.primary, "direct off");
    assert!(scene.scanout.is_none(), "nothing is offered");
}

/// m5a-tables 1.3 rows 2 and 3 and 1.2 row 3: a window an effect of M4's draws (wobbly,
/// a fade) or drawn from its layer is not offered, nor any window while the session is
/// locked; at rest it is offered again.
#[test]
fn effects_layers_and_the_lock_keep_the_window_off_the_planes() {
    let mut rig = Rig::new();
    let facts = output_facts(
        &sdr(),
        ScanoutDepth::Bits8,
        Transform::Normal,
        Capture::None,
        false,
        None,
        None,
    );
    let rest = Rect::new(
        koke_geom::Point::new(0.0, 0.0),
        Size::new(f64::from(W), f64::from(H)).expect("a size"),
    )
    .expect("a rect");

    let mut animated = rig.scene();
    animated.windows[0].visual = Some(VisualState {
        rest,
        drawn: rest,
        alpha: 0.5,
        in_place: 1.0,
        mesh: None,
        squeeze: None,
        crossfade: None,
        rotation: 0.0,
        shader: None,
    });
    rig.planes
        .wish(&facts, &OutputColor::Sdr, &mut animated, &rig.frame, now());
    assert_eq!(animated.scanout, None, "an effect");
    assert_eq!(
        rig.planes
            .fullscreen_source(rig.fixture.output_id())
            .unwrap_err(),
        "window_effect"
    );

    let mut locked = rig.scene();
    locked.lock = Some(SceneLock {
        surface: None,
        cover: SceneCover {
            id: Id::new(),
            color: smithay::backend::renderer::Color32F::new(0.0, 0.0, 0.0, 1.0),
        },
    });
    let locked_facts = output_facts(
        &sdr(),
        ScanoutDepth::Bits8,
        Transform::Normal,
        Capture::None,
        true,
        None,
        None,
    );
    rig.planes.wish(
        &locked_facts,
        &OutputColor::Sdr,
        &mut locked,
        &rig.frame,
        now(),
    );
    assert_eq!(
        rig.planes
            .fullscreen_source(rig.fixture.output_id())
            .unwrap_err(),
        "session_locked"
    );
    assert_eq!(locked.scanout, None, "the lock hides the window");

    let mut at_rest = rig.scene();
    rig.planes
        .wish(&facts, &OutputColor::Sdr, &mut at_rest, &rig.frame, now());
    assert!(at_rest.scanout.is_some(), "at rest");
}

/// The captures riding on a frame stop the planes by their cursor (m5a-tables 1.1): none,
/// frames without the cursor, or one that embeds it; the stronger of two stops wins.
#[test]
fn riding_captures_and_the_stronger_stop() {
    assert_eq!(riding(&[]), Capture::None);
    assert_eq!(either(Capture::None, Capture::NoCursor), Capture::NoCursor);
    assert_eq!(
        either(Capture::Embedded, Capture::NoCursor),
        Capture::Embedded
    );
    assert_eq!(either(Capture::None, Capture::None), Capture::None);
}

/// A change of a scene, given a rectangle to draw in.
type SceneEdit = fn(&mut SceneSnapshot, Rect<f64, koke_geom::GlobalLogical>);

/// The surfaces of the window's tree other than its own, as the compositor knows them.
fn subsurfaces_of(
    rig: &Rig,
) -> Vec<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface> {
    let (_, record) = rig.fixture.state().windows().iter().next().expect("one");
    let root = record
        .window()
        .toplevel()
        .expect("a toplevel")
        .wl_surface()
        .clone();
    smithay::wayland::compositor::get_children(&root)
}

/// J-1854 (m5a-tables 1.3 row 5 and its C2-1 note): Smithay tries the primary plane for the
/// last element left, so a subsurface that covers the output in front of the window's surface
/// (a video player's) is what it would try once the flag rises. The candidate is the tree's
/// front-most surface: a covering subsurface of a format no plane may show (10-bit RGB) keeps
/// the flag down and the frame composited, the window's own 8-bit buffer behind it no
/// candidate; once it shows 8-bit RGB it is the candidate and the primary plane scans it out.
#[test]
fn a_covering_subsurface_in_front_is_the_candidate_and_passes_the_source_check() {
    let mut rig = Rig::new();
    let video = rig.subsurface((0, 0), Fourcc::Xrgb2101010, (W, H));

    let (flags, frame, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert!(!flags.primary, "a 10-bit subsurface in front: {flags:?}");
    assert_eq!(planes.primary, PrimaryOutcome::Composited);
    rig.flip(frame);

    let buffer = rig.dmabuf_of(Fourcc::Xrgb8888, (W, H));
    rig.client
        .attach_subsurface_buffer(video, buffer)
        .expect("the subsurface's buffer");
    rig.settle();
    let (flags, _, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert!(flags.primary, "{flags:?}");
    let PrimaryOutcome::Scanout(scanned) = &planes.primary else {
        panic!("the subsurface on the primary plane: {planes:?}");
    };
    let [subsurface] = &subsurfaces_of(&rig)[..] else {
        panic!("one subsurface");
    };
    assert_eq!(scanned.id, Id::from_wayland_resource(subsurface));
}

/// J-1895 (J-1854: a candidate with a surface tree is offered only if every surface of it
/// Smithay could scan out passes the source check): a covering 8-bit subsurface in front of
/// the window's own 10-bit buffer takes the tree's worst format, so the flag stays down and
/// the frame is composited; once the window's buffer is 8-bit RGB too the subsurface is
/// scanned out.
#[test]
fn a_covering_subsurface_over_a_buffer_no_plane_may_show_is_not_offered() {
    let mut rig = Rig::new();
    rig.show(Fourcc::Xrgb2101010, (W, H));
    let _video = rig.subsurface((0, 0), Fourcc::Xrgb8888, (W, H));

    let (flags, frame, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert!(!flags.primary, "a 10-bit surface behind: {flags:?}");
    assert_eq!(planes.primary, PrimaryOutcome::Composited);
    rig.flip(frame);

    rig.show(Fourcc::Xrgb8888, (W, H));
    let (flags, _, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert!(flags.primary, "{flags:?}");
    let PrimaryOutcome::Scanout(scanned) = &planes.primary else {
        panic!("the subsurface on the primary plane: {planes:?}");
    };
    let [subsurface] = &subsurfaces_of(&rig)[..] else {
        panic!("one subsurface");
    };
    assert_eq!(scanned.id, Id::from_wayland_resource(subsurface));
}

/// W5 with J-1895: a covering 8-bit untagged subsurface in front of the window's own buffer
/// of PQ takes the tree's worst eligibility (`Ineligible(ColorManaged)`): the flag stays
/// down; once the window's surface is untagged again the subsurface is scanned out.
#[test]
fn a_covering_subsurface_over_a_color_managed_buffer_is_not_offered() {
    let mut rig = Rig::new();
    let manager = rig.client.bind_color_manager(2).expect("a manager");
    rig.settle();
    let color = rig
        .client
        .get_color_surface(manager, rig.toplevel)
        .expect("a color object");
    let pq = described(
        &mut rig.client,
        manager,
        TransferFunction::St2084Pq,
        Primaries::Bt2020,
    );
    rig.client
        .set_surface_description(color, pq, 0)
        .expect("a set");
    rig.commit();
    let _video = rig.subsurface((0, 0), Fourcc::Xrgb8888, (W, H));

    let (flags, frame, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert!(!flags.primary, "a PQ surface behind: {flags:?}");
    assert_eq!(planes.primary, PrimaryOutcome::Composited);
    let verdicts: Vec<Candidate> = rig
        .planes
        .judged(&planes)
        .iter()
        .map(|j| j.verdict)
        .collect();
    assert_eq!(
        verdicts,
        [Candidate::Not(CandidateReason::Ineligible(
            ScanoutBlock::ColorManaged
        ))]
    );
    rig.flip(frame);

    rig.client
        .unset_surface_description(color)
        .expect("an unset");
    rig.commit();
    let (flags, _, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert!(flags.primary, "{flags:?}");
    assert!(
        matches!(planes.primary, PrimaryOutcome::Scanout(_)),
        "the subsurface on the primary plane: {planes:?}"
    );
}

/// J-1854: nothing may sit in front of the primary candidate but the cursor: a subsurface
/// that does not cover the output (an OSD over a game) or anything the scene draws over the
/// fullscreen layer (the start's fade, annotate's lines, a debug overlay) keeps the flag down
/// and offers nothing; without them the window is offered again.
#[test]
fn anything_in_front_of_the_candidate_keeps_the_primary_flag_down() {
    let mut rig = Rig::new();
    let osd = rig.subsurface((8, 8), Fourcc::Xrgb8888, (16, 16));
    let mut scene = rig.scene();
    assert!(!rig.wish(&mut scene).primary, "an OSD subsurface in front");
    assert_eq!(scene.scanout, None);
    rig.client.unmap_subsurface(osd).expect("unmapped");
    rig.settle();

    let rect = Rect::new(
        koke_geom::Point::new(0.0, 0.0),
        Size::new(8.0, 8.0).expect("a size"),
    )
    .expect("a rect");
    let fronts: [(&str, SceneEdit); 3] = [
        ("the start's fade", |scene, _| {
            scene.fade = Some(SceneFade {
                id: Id::new(),
                alpha: 0.5,
            });
        }),
        ("annotate's lines", |scene, _| {
            scene.annotations = Some(SceneAnnotations {
                marks: vec![SceneMark {
                    id: Id::new(),
                    from: koke_geom::Point::new(0.0, 0.0),
                    to: koke_geom::Point::new(8.0, 8.0),
                }],
                width: 2.0,
                color: smithay::backend::renderer::Color32F::new(1.0, 0.0, 0.0, 1.0),
            });
        }),
        ("a debug overlay", |scene, rect| {
            scene.overlays = vec![SceneOverlay::Solid(SceneSolid {
                key: OverlayKey(7),
                rect,
                color: smithay::backend::renderer::Color32F::new(1.0, 0.0, 0.0, 1.0),
            })];
        }),
    ];
    for (case, front) in fronts {
        let mut scene = rig.scene();
        front(&mut scene, rect);
        assert!(!rig.wish(&mut scene).primary, "{case}");
        assert_eq!(scene.scanout, None, "{case}");
    }

    let mut scene = rig.scene();
    assert!(rig.wish(&mut scene).primary, "nothing in front");
    assert!(scene.scanout.is_some());
}

/// J-1854: the candidate covers the output opaquely: a buffer with alpha and no opaque
/// region, or one smaller than the output, is not offered (Smithay would scan it out over the
/// CRTC's black, or try what shows around it); the opaque region over all of it makes the
/// alpha buffer a candidate.
#[test]
fn a_candidate_that_does_not_cover_the_output_opaquely_is_not_offered() {
    let mut rig = Rig::new();
    rig.show(Fourcc::Argb8888, (W, H));
    let (flags, frame, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert!(!flags.primary, "alpha without an opaque region: {flags:?}");
    assert_eq!(
        rig.planes
            .fullscreen_source(rig.fixture.output_id())
            .unwrap_err(),
        "nonopaque"
    );
    assert_eq!(planes.primary, PrimaryOutcome::Composited);
    rig.flip(frame);

    rig.show(Fourcc::Xrgb8888, (W / 2, H));
    let mut scene = rig.scene();
    assert!(!rig.wish(&mut scene).primary, "half the output");
    assert_eq!(
        rig.planes
            .fullscreen_source(rig.fixture.output_id())
            .unwrap_err(),
        "geometry"
    );

    rig.client
        .set_opaque_region(rig.toplevel, [0, 0, W, H], &[])
        .expect("an opaque region");
    rig.show(Fourcc::Argb8888, (W, H));
    let (flags, _, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert!(flags.primary, "opaque all over: {flags:?}");
    assert!(matches!(planes.primary, PrimaryOutcome::Scanout(_)));
}

/// J-1853 (m5a-plan C1 wired to D3, ADR-028 decision 8): the cursor's own facts and the
/// chain's cursor plane reach the plane policy, so an SDR output's frames offer a shown theme
/// cursor to the cursor plane, and the fullscreen window behind it is scanned out on the
/// primary plane while the cursor shows on its plane: no GPU work, the cursor not drawn.
/// Without a cursor plane the cursor is composited in front of the window, which keeps the
/// window off the primary plane: the frame is drawn.
#[test]
fn a_shown_cursor_on_its_plane_leaves_the_fullscreen_window_on_the_primary_plane() {
    for cursor_plane in [true, false] {
        let mut rig = Rig::with_planes(FakePlanes {
            primary: true,
            overlays: 0,
            cursor: cursor_plane,
        });
        rig.fixture
            .state_mut()
            .use_cursor_images(Box::new(FakeCursorTheme::with(&["default"])), 24);
        rig.fixture.pointer_at(10.0, 10.0);
        rig.settle();
        rig.show_cursor = true;
        assert!(rig.scene().cursor.is_some(), "the pointer's cursor shows");

        let (flags, frame, planes, _) = rig.frame(Capture::None).expect("a frame");
        let queued = rig
            .render
            .presenter_mut()
            .last_queued()
            .expect("the frame queued");
        assert_eq!(queued.frame.id, frame);
        if cursor_plane {
            assert!(flags.cursor && flags.primary, "{flags:?}");
            assert_eq!(planes.cursor, CursorOutcome::OnPlane);
            assert!(
                matches!(planes.primary, PrimaryOutcome::Scanout(_)),
                "{planes:?}"
            );
            assert_eq!(queued.frame.gpu_work, None, "nothing drawn");
        } else {
            assert!(!flags.cursor, "no cursor plane: {flags:?}");
            assert_eq!(planes.primary, PrimaryOutcome::Composited);
            assert!(queued.frame.gpu_work.is_some(), "the cursor drawn");
        }
    }
}

/// m5a-plan D4 end to end (m5a-tables 3.4) and J-1761: the window's dmabuf feedback follows
/// the frames from the scene through the policy and the chain to the client. Scanned out, it
/// gets the scanout tranche first; a frame its presenter composites without trying the planes
/// (`composite_next`, as after a device rebuild) sends nothing, nor does the next scan out
/// (no round trip through the render tranche); a capture's refusal brings the render tranche,
/// and its end the scanout tranche again.
#[test]
fn the_dmabuf_feedback_follows_the_frames_from_the_scene_to_the_client() {
    let mut rig = Rig::new();
    rig.feed();
    assert_eq!(rig.feedbacks(), (1, false), "the global's render tranche");

    let (_, first, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert!(matches!(planes.primary, PrimaryOutcome::Scanout(_)));
    assert_eq!(
        rig.feedbacks(),
        (2, true),
        "scanned out: the scanout tranche"
    );
    rig.flip(first);

    rig.render.presenter_mut().composite_next();
    rig.commit();
    let (_, forced, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert_eq!(planes.primary, PrimaryOutcome::Composited, "composited");
    assert_eq!(
        rig.feedbacks(),
        (2, true),
        "a forced composite sends nothing"
    );
    rig.flip(forced);
    rig.commit();
    let (_, again, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert!(matches!(planes.primary, PrimaryOutcome::Scanout(_)));
    assert_eq!(rig.feedbacks(), (2, true), "nor the scan out after it");
    rig.flip(again);

    let (_, captured, _, _) = rig.frame(Capture::NoCursor).expect("a frame");
    assert_eq!(rig.feedbacks(), (3, false), "a capture: the render tranche");
    rig.flip(captured);
    rig.commit();
    rig.frame(Capture::None).expect("a frame");
    assert_eq!(
        rig.feedbacks(),
        (4, true),
        "the capture's end: the scanout tranche"
    );
}

/// m5a-plan 4.5 筋書き (1) from the client's side (H-E4, ADR-028 decision 10): the buffer
/// a fullscreen client replaced stays unreleased while it is on screen and while the frame
/// showing the next one waits for its flip; that flip retires its hold and releases it.
#[test]
fn a_replaced_buffer_is_released_at_the_flip_that_retires_its_hold() {
    let mut rig = Rig::new();
    let shown = rig.buffer;
    let (_, first, _, _) = rig.frame(Capture::None).expect("a frame");
    rig.flip(first);

    rig.commit();
    assert!(!rig.released(shown), "on screen");
    let (_, second, _, _) = rig.frame(Capture::None).expect("a frame");
    assert!(!rig.released(shown), "on screen until the next flip");

    rig.flip(second);
    assert!(rig.released(shown), "retired by the flip");
    assert!(!rig.released(rig.buffer), "the one on screen now");
}

/// 筋書き (6) (H-E15, ADR-021 decision 6): a device rebuild keeps what the planes hold (KMS
/// still scans it out); the first frame after it is composited whatever the wish
/// (`composite_next`, a new renderer), and its flip retires the hold.
#[test]
fn a_rebuild_keeps_the_holds_until_the_composited_frame_flips() {
    let mut rig = Rig::new();
    let shown = rig.buffer;
    let (_, first, _, _) = rig.frame(Capture::None).expect("a frame");
    rig.flip(first);

    rig.renderer = RecordingRenderer::new();
    rig.render.presenter_mut().composite_next();
    assert_eq!(rig.holds(), [HoldState::OnScreen(first)], "untouched");
    rig.commit();
    let (flags, composited, planes, changed) = rig.frame(Capture::None).expect("a frame");
    assert!(flags.primary, "the wish is the policy's: {flags:?}");
    assert_eq!(planes.primary, PrimaryOutcome::Composited, "forced");
    assert!(changed);
    assert_eq!(rig.holds(), [HoldState::OnScreen(first)]);
    assert!(!rig.released(shown));

    rig.flip(composited);
    assert_eq!(rig.holds(), []);
    assert!(rig.released(shown));
}

/// 筋書き (7): the same buffer scanned out on one output and composited on another. The
/// second output's frame samples it (the app holds its client buffers until the frame's GPU
/// point); the first output's flip of the next buffer retires its hold, and the buffer is
/// released only once the second output's GPU work is done with it too.
#[test]
fn a_buffer_scanned_out_on_one_output_and_composited_on_another_waits_for_both() {
    let mut rig = Rig::new();
    let shared = rig.buffer;
    let mut other = fake_render(FakePlanes::default());
    let (_, first, _, _) = rig.frame(Capture::None).expect("a frame");
    rig.flip(first);
    let scene = rig.scene();
    let FrameOutcome::Queued {
        frame,
        client_buffers,
        planes,
        ..
    } = other
        .present(&mut rig.renderer, &scene, PlaneFlags::COMPOSITE)
        .expect("presented")
    else {
        panic!("the other output's frame");
    };
    assert_eq!(planes.primary, PrimaryOutcome::Composited);
    assert!(frame.gpu_work.is_some(), "the other output draws it");
    assert_eq!(client_buffers.len(), 1, "and samples it");
    other
        .presenter_mut()
        .flipped()
        .expect("no error")
        .expect("the flip");

    rig.commit();
    let (_, second, _, _) = rig.frame(Capture::None).expect("a frame");
    rig.flip(second);
    assert_eq!(rig.holds(), [HoldState::OnScreen(second)], "retired here");
    assert!(
        !rig.released(shared),
        "the other output's GPU work samples it"
    );

    drop(client_buffers);
    assert!(rig.released(shared), "its GPU work done");
}

/// 筋書き (10) (H-E19): the client destroys its window while the planes scan its buffer
/// out: the hold stays (the buffer is on screen) and the buffer is not released until the
/// next flip, of the frame without the window, retires it.
#[test]
fn a_destroyed_window_keeps_its_buffer_held_until_the_next_flip() {
    let mut rig = Rig::new();
    let shown = rig.buffer;
    let (_, first, _, _) = rig.frame(Capture::None).expect("a frame");
    rig.flip(first);

    rig.client
        .destroy_toplevel(rig.toplevel)
        .expect("destroyed");
    rig.settle();
    assert_eq!(rig.holds(), [HoldState::OnScreen(first)]);
    assert!(!rig.released(shown), "still on screen");

    let (flags, without, planes, changed) = rig.frame(Capture::None).expect("a frame");
    assert!(!flags.primary, "no window: {flags:?}");
    assert_eq!(planes.primary, PrimaryOutcome::Composited);
    assert!(changed);
    assert!(!rig.released(shown), "until the flip");
    rig.flip(without);
    assert_eq!(rig.holds(), []);
    assert_eq!(rig.census.snapshot().count(SCANOUT_HOLDS), 0);
    assert!(rig.released(shown));
}

/// The wish follows M4's effects end to end (m5a-tables 1.3 row 2, 4.12): grabbed with
/// wobbly, the scanned-out window is composited on its mesh (a new path: the render state is
/// invalidated, the held buffer retires at the flip); at rest again it is scanned out again.
#[test]
fn wobbly_composites_the_window_and_its_rest_scans_it_out_again() {
    let mut rig = Rig::new();
    let (_, first, _, _) = rig.frame(Capture::None).expect("a frame");
    rig.flip(first);
    let rest = Rect::new(
        koke_geom::Point::new(0.0, 0.0),
        Size::new(f64::from(W), f64::from(H)).expect("a size"),
    )
    .expect("a rect");
    let mut wobbly = koke_anim::Wobbly::new(
        rest,
        Scale120::ONE,
        koke_anim::WobblyParams::new(0.5, 0.5).expect("wobbly's parameters"),
        now(),
    );
    wobbly.grab(koke_geom::Point::new(8.0, 8.0), now());
    let mesh = wobbly.sample(now());

    rig.commit();
    let (flags, wobbling, planes, changed) = rig
        .frame_with(Capture::None, |scene| {
            scene.windows[0].visual = Some(VisualState {
                mesh: Some(mesh),
                ..VisualState::identity(rest)
            });
        })
        .expect("a frame");
    assert!(!flags.primary, "{flags:?}");
    assert_eq!(planes.primary, PrimaryOutcome::Composited);
    assert!(changed, "scanout → composited");
    assert_eq!(rig.render.scene_mut().invalidations(), 2);
    rig.flip(wobbling);
    assert_eq!(rig.holds(), [], "the composited frame retired the hold");

    rig.commit();
    let (flags, _, planes, changed) = rig.frame(Capture::None).expect("a frame");
    assert!(flags.primary);
    assert!(matches!(planes.primary, PrimaryOutcome::Scanout(_)));
    assert!(changed);
}

/// A framebuffer effect end to end (m5a-tables 1.2 row 6, I6): M4's backdrop (Invert) over
/// part of the output reads the framebuffer under it, so the frame allows no plane but the
/// cursor's and is composited (a new path); without it the window is scanned out again.
#[test]
fn a_backdrop_invert_composites_the_frame_and_its_end_scans_out_again() {
    let mut rig = Rig::new();
    let (_, first, _, _) = rig.frame(Capture::None).expect("a frame");
    rig.flip(first);
    let rect = Rect::new(
        koke_geom::Point::new(8.0, 8.0),
        Size::new(16.0, 16.0).expect("a size"),
    )
    .expect("a rect");

    rig.commit();
    let (flags, inverted, planes, changed) = rig
        .frame_with(Capture::None, |scene| {
            scene.overlays = vec![SceneOverlay::Backdrop(SceneBackdrop {
                key: OverlayKey(3),
                rect,
                effect: BackdropEffect::Invert,
            })];
        })
        .expect("a frame");
    assert_eq!(
        flags,
        PlaneFlags::COMPOSITE,
        "only the cursor's plane could be allowed"
    );
    assert_eq!(planes.primary, PrimaryOutcome::Composited);
    assert!(changed);
    rig.flip(inverted);
    assert_eq!(rig.holds(), []);

    rig.commit();
    let (flags, _, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert!(flags.primary);
    assert!(matches!(planes.primary, PrimaryOutcome::Scanout(_)));
}

/// m5b-plan 4.2's regression of a return from direct scanout (ADR-011 decision 5): a
/// window's surface whose color changes while it is scanned out (its description alone, with
/// no buffer and so no damage) comes back to composition whole, not over the scene's pixels
/// of before: the scanout left the scene unknown.
#[test]
fn a_color_changed_on_the_plane_comes_back_to_composition_whole() {
    let mut rig = Rig::new();
    let manager = rig.client.bind_color_manager(2).expect("a manager");
    rig.settle();
    let (_, first, planes, changed) = rig.frame(Capture::None).expect("a frame");
    assert!(matches!(planes.primary, PrimaryOutcome::Scanout(_)));
    assert!(changed);
    rig.flip(first);

    let color = rig
        .client
        .get_color_surface(manager, rig.toplevel)
        .expect("a color object");
    let creator = rig.client.create_params(manager).expect("a creator");
    for request in [
        ParamsRequest::TfNamed(TransferFunction::St2084Pq.into()),
        ParamsRequest::PrimariesNamed(Primaries::Bt2020.into()),
    ] {
        rig.client.params(creator, request).expect("a request");
    }
    let pq = rig.client.create_from_params(creator).expect("a create");
    rig.client
        .set_surface_description(color, pq, 0)
        .expect("a set");
    rig.client
        .commit(rig.toplevel)
        .expect("the description alone");
    rig.settle();
    let (_, record) = rig.fixture.state().windows().iter().next().expect("one");
    let surface = record
        .window()
        .toplevel()
        .expect("a toplevel")
        .wl_surface()
        .clone();
    assert!(
        surface_color_plan(&surface).is_some_and(|plan| plan.description.is_some()),
        "the new color applied"
    );

    // No capture: the color alone keeps the window off the plane (W5).
    let (_, _, planes, changed) = rig.frame(Capture::None).expect("a frame");

    assert_eq!(planes.primary, PrimaryOutcome::Composited);
    assert!(changed);
    let last = rig.renderer.frames().last().expect("a recorded frame");
    assert!(
        // Drawn in its new color (W1): its decode, whole.
        last.ops.iter().any(|op| matches!(
            op,
            RecordedOp::Texture { damage, .. } | RecordedOp::SurfaceColor { damage, .. }
                if damage.iter().any(|r| r.size == (W, H).into())
        )),
        "the composited frame draws the window whole: {:?}",
        last.ops
    );
}

/// The description of `tf` on `primaries`, made by a creator of `manager`.
fn described(
    client: &mut TestClient,
    manager: ClientColorManager,
    tf: TransferFunction,
    primaries: Primaries,
) -> ClientImageDescription {
    let creator = client.create_params(manager).expect("a creator");
    for request in [
        ParamsRequest::TfNamed(tf.into()),
        ParamsRequest::PrimariesNamed(primaries.into()),
    ] {
        client.params(creator, request).expect("a request");
    }
    client.create_from_params(creator).expect("a create")
}

/// m5b-plan W5 (3 の 22 and 23, 6.3's checks; ADR-029 decision 27): the plane policy reads
/// each candidate's eligibility. On an SDR output without a capture, a fullscreen window of
/// PQ on BT.2020 is composited, its verdict `Ineligible(ColorManaged)` and its feedback the
/// render tranche only; of gamma 2.2 on sRGB's primaries (the blend space's identity) it is
/// scanned out again, and untagged again too.
#[test]
fn only_a_window_of_identity_color_is_scanned_out() {
    let mut rig = Rig::new();
    let manager = rig.client.bind_color_manager(2).expect("a manager");
    rig.settle();
    rig.feed();
    let color = rig
        .client
        .get_color_surface(manager, rig.toplevel)
        .expect("a color object");
    let pq = described(
        &mut rig.client,
        manager,
        TransferFunction::St2084Pq,
        Primaries::Bt2020,
    );
    let gamma22 = described(
        &mut rig.client,
        manager,
        TransferFunction::Gamma22,
        Primaries::Srgb,
    );
    let (_, first, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert!(matches!(planes.primary, PrimaryOutcome::Scanout(_)));
    assert!(rig.feedbacks().1, "the scanout tranche first");
    rig.flip(first);

    rig.client
        .set_surface_description(color, pq, 0)
        .expect("a set");
    rig.commit();
    let (flags, frame, planes, changed) = rig.frame(Capture::None).expect("a frame");
    assert!(!flags.primary, "{flags:?}");
    assert_eq!(planes.primary, PrimaryOutcome::Composited);
    assert!(changed);
    let verdicts: Vec<Candidate> = rig
        .planes
        .judged(&planes)
        .iter()
        .map(|j| j.verdict)
        .collect();
    assert_eq!(
        verdicts,
        [Candidate::Not(CandidateReason::Ineligible(
            ScanoutBlock::ColorManaged
        ))]
    );
    assert!(!rig.feedbacks().1, "the render tranche only");
    rig.flip(frame);

    for (what, set) in [("gamma 2.2 on sRGB", true), ("untagged again", false)] {
        if set {
            rig.client
                .set_surface_description(color, gamma22, 0)
                .expect("a set");
        } else {
            rig.client
                .unset_surface_description(color)
                .expect("an unset");
        }
        rig.commit();
        let (flags, frame, planes, _) = rig.frame(Capture::None).expect("a frame");
        assert!(flags.primary, "{what}: {flags:?}");
        assert!(
            matches!(planes.primary, PrimaryOutcome::Scanout(_)),
            "{what}: {planes:?}"
        );
        rig.flip(frame);
    }
}

/// CP-M5b-4 K1-1 (J-3007 for a window's layer; m5a-tables 3.4): under the curve a window of
/// two surfaces is its raw layer, adapted once (D-2), and the layer's outcome stands for the
/// surfaces it shows. A covering video subsurface scanned out gets the scanout tranche; tagged
/// PQ on BT.2020, its window is drawn as the layer the runtime attaches, the subsurface gets
/// the render tranche, and this output stays its primary scan-out output.
#[test]
fn a_surface_drawn_in_its_windows_layer_gets_the_render_tranche() {
    let mut rig = Rig::new();
    let manager = rig.client.bind_color_manager(2).expect("a manager");
    rig.settle();
    rig.feed();
    let video = rig.subsurface((0, 0), Fourcc::Xrgb8888, (W, H));
    rig.client
        .request_surface_dmabuf_feedback(video)
        .expect("the video's feedback");
    rig.settle();
    let [played] = &subsurfaces_of(&rig)[..] else {
        panic!("one subsurface");
    };
    let played = played.clone();
    let scanout = |client: &TestClient| {
        client
            .surface_dmabuf_feedback(video)
            .and_then(|report| report.tranches.first())
            .is_some_and(|tranche| tranche.scanout)
    };

    let (_, first, planes, _) = rig.frame(Capture::None).expect("a frame");
    let PrimaryOutcome::Scanout(scanned) = &planes.primary else {
        panic!("the video on the primary plane: {planes:?}");
    };
    assert_eq!(scanned.id, Id::from_wayland_resource(&played));
    assert!(scanout(&rig.client), "the scanout tranche first");
    rig.flip(first);

    let color = rig
        .client
        .get_color_surface(manager, video)
        .expect("a color object");
    let pq = described(
        &mut rig.client,
        manager,
        TransferFunction::St2084Pq,
        Primaries::Bt2020,
    );
    rig.client
        .set_surface_description(color, pq, 0)
        .expect("a set");
    let buffer = rig.dmabuf_of(Fourcc::Xrgb8888, (W, H));
    rig.client
        .attach_subsurface_buffer(video, buffer)
        .expect("the video's frame");
    rig.settle();
    let texture = rig
        .renderer
        .import_memory(
            &vec![0; (W * H * 4) as usize],
            Fourcc::Argb8888,
            (W, H).into(),
            false,
        )
        .expect("an import");
    let layer = SceneWindowLayer {
        id: Id::new(),
        texture: std::rc::Rc::new(texture.clone()),
        rect: smithay::utils::Rectangle::from_size((W, H).into()),
        scale: Scale120::ONE,
        revision: 1,
    };
    let sent = rig.client.surface_dmabuf_feedbacks(video);

    let (flags, _, planes, _) = rig
        .frame_with(Capture::None, |scene| scene.windows[0].layer = Some(layer))
        .expect("a frame");

    assert!(!flags.primary, "{flags:?}");
    assert_eq!(planes.primary, PrimaryOutcome::Composited);
    let last = rig.renderer.frames().last().expect("a recorded frame");
    let drawn: Vec<_> = last
        .ops
        .iter()
        .filter_map(|op| match op {
            RecordedOp::Texture { texture, .. } | RecordedOp::SurfaceColor { texture, .. } => {
                Some(texture)
            }
            _ => None,
        })
        .collect();
    assert_eq!(drawn, [&texture], "the window drawn as its layer alone");
    let judged = rig.planes.judged(&planes);
    assert!(
        judged.iter().any(|j| *j.surface == played),
        "the video is judged"
    );
    for j in &judged {
        let primary = smithay::wayland::compositor::with_states(j.surface, |data| {
            smithay::desktop::utils::surface_primary_scanout_output(j.surface, data)
        });
        assert_eq!(
            primary.as_ref(),
            Some(rig.render.output()),
            "still this output's"
        );
    }
    assert!(
        rig.client.surface_dmabuf_feedbacks(video) > sent,
        "a feedback sent"
    );
    assert!(!scanout(&rig.client), "the render tranche only");
}

/// J-3072 (CP-M5b-4 K1's open item; m5a-tables 3.4, ADR-028 decision 11): a window fx
/// draws is composited from its effect's elements, which name its surface in the output's
/// effect namespace and carry no outcome of their own. A fullscreen window scanned out gets
/// the scanout tranche; faded (its surface on a plane) and wobbling (on a mesh) it gets the
/// render tranche, sent once it is composited; at rest after each it is scanned out again
/// with the scanout tranche.
#[test]
fn a_window_drawn_by_its_effect_gets_the_render_tranche() {
    let mut rig = Rig::new();
    rig.feed();
    let (_, first, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert!(matches!(planes.primary, PrimaryOutcome::Scanout(_)));
    assert!(rig.feedbacks().1, "the scanout tranche first");
    rig.flip(first);
    let rest = Rect::new(
        koke_geom::Point::new(0.0, 0.0),
        Size::new(f64::from(W), f64::from(H)).expect("a size"),
    )
    .expect("a rect");
    let mut wobbly = koke_anim::Wobbly::new(
        rest,
        Scale120::ONE,
        koke_anim::WobblyParams::new(0.5, 0.5).expect("wobbly's parameters"),
        now(),
    );
    wobbly.grab(koke_geom::Point::new(8.0, 8.0), now());
    let faded = VisualState {
        alpha: 0.5,
        ..VisualState::identity(rest)
    };
    let bent = VisualState {
        mesh: Some(wobbly.sample(now())),
        ..VisualState::identity(rest)
    };

    for (what, visual) in [("faded", faded), ("wobbling", bent)] {
        let (sent, _) = rig.feedbacks();
        rig.commit();
        let (_, frame, planes, _) = rig
            .frame_with(Capture::None, |scene| {
                scene.windows[0].visual = Some(visual.clone());
            })
            .expect("a frame");
        assert_eq!(planes.primary, PrimaryOutcome::Composited, "{what}");
        let (now_sent, scanout) = rig.feedbacks();
        assert!(now_sent > sent, "{what}: a feedback sent");
        assert!(!scanout, "{what}: the render tranche only");
        rig.flip(frame);

        rig.commit();
        let (_, frame, planes, _) = rig.frame(Capture::None).expect("a frame");
        assert!(
            matches!(planes.primary, PrimaryOutcome::Scanout(_)),
            "{what}: at rest"
        );
        assert!(rig.feedbacks().1, "{what}: the scanout tranche again");
        rig.flip(frame);
    }
}

/// W5 on the overlay planes: a video subsurface of PQ on BT.2020 is not offered to them
/// (`Ineligible(ColorManaged)`) and is composited; untagged, it is on an overlay plane.
#[test]
fn a_color_managed_video_is_not_offered_to_the_overlay_planes() {
    let mut rig = Rig::with_planes(FakePlanes {
        primary: true,
        overlays: 1,
        cursor: false,
    });
    let manager = rig.client.bind_color_manager(2).expect("a manager");
    rig.settle();
    let video = rig.video((16, 12), (32, 24));
    let color = rig
        .client
        .get_color_surface(manager, video)
        .expect("a color object");
    let pq = described(
        &mut rig.client,
        manager,
        TransferFunction::St2084Pq,
        Primaries::Bt2020,
    );
    rig.client
        .set_surface_description(color, pq, 0)
        .expect("a set");
    rig.play(video, (32, 24));

    let (flags, frame, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert!(flags.overlay, "the planes are allowed: {flags:?}");
    assert_eq!(planes.overlays, [], "the video is composited");
    let verdicts: Vec<Candidate> = rig
        .planes
        .judged(&planes)
        .iter()
        .map(|j| j.verdict)
        .collect();
    assert_eq!(
        verdicts,
        [Candidate::Not(CandidateReason::Ineligible(
            ScanoutBlock::ColorManaged
        ))]
    );
    rig.flip(frame);

    rig.client
        .unset_surface_description(color)
        .expect("an unset");
    rig.play(video, (32, 24));
    let (_, frame, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert_eq!(planes.overlays.len(), 1, "on an overlay plane: {planes:?}");
    rig.flip(frame);
}

/// m5a-plan D5 (m5a-tables 1.3 row 6, ADR-028 decision 5): a surface whose buffers come at
/// a video's rate is offered to the overlay planes; a video subsurface of a player's window
/// shows on an overlay plane over the composited window, its buffer held like the primary
/// plane's; a surface that committed once is not offered and is composited.
#[test]
fn a_video_subsurface_is_scanned_out_on_an_overlay_plane() {
    let mut rig = Rig::with_planes(FakePlanes {
        primary: true,
        overlays: 1,
        cursor: false,
    });
    let still = rig.subsurface((0, 0), Fourcc::Xrgb8888, (16, 16));
    let video = rig.video((16, 12), (32, 24));
    let [_, played] = &subsurfaces_of(&rig)[..] else {
        panic!("two subsurfaces");
    };
    let played = Id::from_wayland_resource(played);

    let (flags, first, planes, changed) = rig.frame(Capture::None).expect("a frame");
    assert!(flags.overlay && !flags.primary, "{flags:?}");
    let [on_overlay] = &planes.overlays[..] else {
        panic!("the video on an overlay plane: {planes:?}");
    };
    assert_eq!(on_overlay.id, played);
    assert_eq!(planes.primary, PrimaryOutcome::Composited);
    assert!(changed, "composited → an overlay: a new path");
    assert_eq!(
        rig.holds(),
        [HoldState::Queued(first)],
        "the overlay's buffer is held"
    );
    rig.flip(first);
    let _ = (still, video);
}

/// J-1901: a synchronized video subsurface (its commits apply with its parent's) counts
/// each new buffer when the parent's commit applies it, before Smithay's buffer handling of
/// the parent's tree takes it: it is offered to the overlay planes like a desynchronized one.
#[test]
fn a_synchronized_video_subsurface_is_scanned_out_on_an_overlay_plane() {
    let mut rig = Rig::with_planes(FakePlanes {
        primary: true,
        overlays: 1,
        cursor: false,
    });
    rig.show(Fourcc::Argb8888, (W, H));
    let size = (32, 24);
    let video = rig.subsurface((16, 12), Fourcc::Xrgb8888, size);
    rig.client
        .set_subsurface_sync(video, true)
        .expect("synchronized");
    for _ in 0..VIDEO_FRAMES {
        let buffer = rig.dmabuf_of(Fourcc::Xrgb8888, size);
        rig.client
            .attach_subsurface_buffer(video, buffer)
            .expect("a video frame");
        rig.client
            .commit(rig.toplevel)
            .expect("the parent's commit");
    }
    rig.settle();
    let [played] = &subsurfaces_of(&rig)[..] else {
        panic!("one subsurface");
    };
    let played = Id::from_wayland_resource(played);

    let (flags, _, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert!(flags.overlay, "{flags:?}");
    let [on_overlay] = &planes.overlays[..] else {
        panic!("the video on an overlay plane: {planes:?}");
    };
    assert_eq!(on_overlay.id, played);
}

/// The overlay planes are offered four candidates at most, the largest first (ADR-028
/// decision 5): with five videos and four overlay planes the smallest is composited.
#[test]
fn the_four_largest_videos_are_offered_to_the_overlay_planes() {
    let mut rig = Rig::with_planes(FakePlanes {
        primary: true,
        overlays: 4,
        cursor: false,
    });
    rig.show(Fourcc::Argb8888, (W, H));
    let sizes = [(8, 8), (12, 12), (10, 10), (14, 14), (9, 9)];
    for (i, size) in (0..).zip(sizes) {
        let video = rig.subsurface((i * 12, 0), Fourcc::Xrgb8888, size);
        rig.play(video, size);
    }
    let subsurfaces = subsurfaces_of(&rig);
    let smallest = Id::from_wayland_resource(&subsurfaces[0]);

    let (flags, _, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert!(flags.overlay);
    assert_eq!(planes.overlays.len(), 4, "{planes:?}");
    assert!(planes.overlays.iter().all(|o| o.id != smallest));
    assert_eq!(
        planes.elements.get(&smallest),
        Some(&ElementOutcome::Rendering(None)),
        "not offered: composited without a reason"
    );
}

/// m5a-plan 4.12 for the overlay planes: a video on an overlay that moves, shrinks or goes
/// takes another path, and the frame invalidates the render state (the composited scene is
/// drawn anew in full); a new buffer of the video in the same place does not.
#[test]
fn a_video_moving_shrinking_or_going_off_its_overlay_invalidates_the_render_state() {
    let mut rig = Rig::with_planes(FakePlanes {
        primary: true,
        overlays: 1,
        cursor: false,
    });
    let video = rig.video((16, 12), (32, 24));
    let (_, first, _, _) = rig.frame(Capture::None).expect("a frame");
    rig.flip(first);
    let invalidations = rig.render.scene_mut().invalidations();

    rig.play(video, (32, 24));
    let (_, again, planes, changed) = rig.frame(Capture::None).expect("a frame");
    assert_eq!(planes.overlays.len(), 1);
    assert!(!changed, "the next buffer in the same place");
    rig.flip(again);

    rig.client
        .set_subsurface_position(video, (8, 8))
        .expect("moved");
    rig.client
        .commit(rig.toplevel)
        .expect("the parent's commit");
    rig.play(video, (32, 24));
    let (_, moved, planes, changed) = rig.frame(Capture::None).expect("a frame");
    assert_eq!(planes.overlays.len(), 1);
    assert!(changed, "moved");
    rig.flip(moved);

    rig.play(video, (16, 12));
    let (_, shrunk, planes, changed) = rig.frame(Capture::None).expect("a frame");
    assert_eq!(planes.overlays.len(), 1);
    assert!(changed, "shrunk");
    rig.flip(shrunk);

    rig.client.unmap_subsurface(video).expect("unmapped");
    rig.settle();
    let (_, gone, planes, changed) = rig.frame(Capture::None).expect("a frame");
    assert_eq!(planes.overlays, []);
    assert!(changed, "gone");
    rig.flip(gone);
    assert_eq!(rig.holds(), []);
    assert_eq!(
        rig.render.scene_mut().invalidations(),
        invalidations + 3,
        "each change of the path invalidated the render state once"
    );
}

/// m5a-plan 4.5 筋書き (11): the video leaves its overlay for the composited frame (a capture
/// starts): that frame samples its buffer on the GPU, its flip retires the overlay's hold,
/// and the buffer is released only once the client replaced it and the GPU work is done.
#[test]
fn a_video_back_to_composition_is_released_after_the_gpu_reads_it() {
    let mut rig = Rig::with_planes(FakePlanes {
        primary: true,
        overlays: 1,
        cursor: false,
    });
    let video = rig.video((16, 12), (32, 24));
    let shown = rig.play(video, (32, 24));
    let (_, first, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert_eq!(planes.overlays.len(), 1);
    drop(planes);
    rig.flip(first);

    let mut scene = rig.scene();
    let facts = rig.facts(Capture::NoCursor, false);
    let flags = rig
        .planes
        .wish(&facts, &OutputColor::Sdr, &mut scene, &rig.frame, now());
    let FrameOutcome::Queued {
        frame,
        client_buffers,
        planes,
        ..
    } = rig
        .render
        .present(&mut rig.renderer, &scene, flags)
        .expect("presented")
    else {
        panic!("a composited frame");
    };
    assert_eq!(planes.overlays, [], "composited");
    assert!(frame.gpu_work.is_some(), "the GPU samples the video");
    assert!(rig.planes.queued(frame.id, &planes), "a new path");
    rig.flip(frame.id);
    assert_eq!(rig.holds(), [], "the flip retired the overlay's hold");

    rig.play(video, (32, 24));
    assert!(
        !rig.released(shown),
        "the composited frame's GPU work still reads it"
    );
    drop(client_buffers);
    assert!(rig.released(shown), "its GPU work done");
}

/// The rig of judgment-log 143.2 and 143.3 (the UHD 620's and the Arc's stop, J-11010): one
/// overlay plane, the chain checking the repair as kokeWM does ([`FakeScanout`]: Smithay's
/// stand-in of an opaque element on an overlay, drawn alone through kokeWM's coverage
/// check), a player's window composited once (the scene known), then its XRGB8888 video
/// (opaque: no alpha) taken onto the overlay. The frame that took it changed the path and
/// invalidated the render state, so the next frame draws an unknown scene in full. Returns
/// the video.
fn opaque_video_on_its_overlay(rig: &mut Rig) -> ClientSubsurface {
    rig.render
        .presenter_mut()
        .chain_mut()
        .check_repair_like_kokewm();
    rig.show(Fourcc::Argb8888, (W, H));
    let (_, first, planes, _) = rig.frame(Capture::None).expect("a composited frame");
    assert_eq!(planes.overlays, [], "nothing at the video's rate yet");
    rig.flip(first);
    let video = rig.subsurface((16, 12), Fourcc::Xrgb8888, (32, 24));
    rig.play(video, (32, 24));
    let (flags, taken, planes, changed) = rig.frame(Capture::None).expect("a frame");
    assert!(flags.overlay, "{flags:?}");
    assert_eq!(
        planes.overlays.len(),
        1,
        "the video on the overlay: {planes:?}"
    );
    assert!(changed, "composited → an overlay: a new path");
    rig.flip(taken);
    video
}

/// The video commits its next buffer (still at a video's rate).
fn next_video_frame(rig: &mut Rig, video: ClientSubsurface) {
    let buffer = rig.dmabuf_of(Fourcc::Xrgb8888, (32, 24));
    rig.client
        .attach_subsurface_buffer(video, buffer)
        .expect("a video frame");
    rig.settle();
}

/// judgment-log 143.2 (J-11010, the safety net), as 143.3 has it once Smithay's stand-in
/// repairs its area (J-11011's failures of any cause): a frame that fails to render while
/// an opaque video is on its overlay is followed by a composited one (no client buffer on a
/// plane) whatever the policy still wishes, and that one is queued.
#[test]
fn a_frame_that_fails_to_render_with_an_overlay_is_drawn_composited_next() {
    let mut rig = Rig::with_planes(FakePlanes {
        primary: true,
        overlays: 1,
        cursor: false,
    });
    let video = opaque_video_on_its_overlay(&mut rig);

    next_video_frame(&mut rig, video);
    rig.render
        .presenter_mut()
        .chain_mut()
        .fail_next_draw(DrawFailure::Render);
    let failed = rig.try_frame(Capture::None).expect_err("injected");
    assert!(matches!(failed, PresentError::Render(_)), "{failed:?}");

    let (flags, retried, planes, changed) = rig.frame(Capture::None).expect("the retry");
    assert!(
        flags.overlay,
        "the policy still wishes the overlay: {flags:?}"
    );
    assert_eq!(planes.allowed, PlaneFlags::COMPOSITE, "drawn composited");
    assert_eq!(planes.overlays, [], "{planes:?}");
    assert_eq!(planes.primary, PrimaryOutcome::Composited);
    assert!(changed, "an overlay → composited: a new path");
    let queued = rig
        .render
        .presenter_mut()
        .last_queued()
        .expect("the retry queued");
    assert_eq!(queued.frame.id, retried);
    assert!(queued.frame.gpu_work.is_some(), "the GPU drew the video");
}

/// judgment-log 143.3 (Smithay patch 17): while the opaque video stays a candidate, each of
/// its frames keeps it on the overlay, the first one after the take redrawing the unknown
/// scene in full: Smithay's stand-in clears what it claims, so the frame repairs the scene,
/// no present fails and none is composited. Before the patch the stand-in drew nothing: the
/// frame after the take failed, and (with the safety net of 143.2) frames that failed and
/// composited ones came by turns; before the net, the ninth failure in a row ended the
/// session (exit status 4).
#[test]
fn an_opaque_video_kept_on_an_overlay_is_redrawn_without_a_failure() {
    let mut rig = Rig::with_planes(FakePlanes {
        primary: true,
        overlays: 1,
        cursor: false,
    });
    let video = opaque_video_on_its_overlay(&mut rig);

    for n in 1..=12 {
        next_video_frame(&mut rig, video);
        let (_, frame, planes, changed) = rig
            .try_frame(Capture::None)
            .unwrap_or_else(|e| panic!("frame {n} after the take: {e:?}"))
            .unwrap_or_else(|| panic!("frame {n} after the take: queued"));
        assert_eq!(planes.overlays.len(), 1, "frame {n}: {planes:?}");
        assert_ne!(planes.allowed, PlaneFlags::COMPOSITE, "frame {n}");
        assert!(!changed, "frame {n}: the same path");
        rig.flip(frame);
    }
}

/// judgment-log 143.7 (the hwfix review's m1; the Arc study's E5), pinned: an invalidation
/// that is no new plane path, while the opaque video stays on its overlay, makes the
/// video's next frame redraw the unknown scene in full with Smithay's stand-in in front, as
/// the take did: the session resumed after a VT switch (the device paused, its outputs
/// turned off, the chain read back), the head powered on after a DPMS off, the machine
/// woken from a suspend, the output moved in the layout. Each such frame is queued without
/// a failure, the video still on its overlay (patch 17's clear repairs the stand-in's area
/// whatever invalidated the scene). Before the patch no scene with the stand-in in front
/// was ever repaired.
#[test]
fn an_opaque_video_on_its_overlay_is_redrawn_without_a_failure_after_any_invalidation() {
    use crate::output::InvalidateReason;

    let mut rig = Rig::with_planes(FakePlanes {
        primary: true,
        overlays: 1,
        cursor: false,
    });
    let video = opaque_video_on_its_overlay(&mut rig);
    redrawn_with_the_video_on_its_overlay(&mut rig, video, "the take");

    for reason in [
        InvalidateReason::SessionResumed,
        InvalidateReason::PowerOn,
        InvalidateReason::Woke,
        InvalidateReason::Moved,
    ] {
        let presenter = rig.render.presenter_mut();
        match reason {
            InvalidateReason::SessionResumed => {
                presenter.chain_mut().set_active(false);
                presenter.chain_mut().set_active(true);
                presenter.chain_mut().turn_outputs_off();
                presenter.resume().expect("resumed");
            }
            InvalidateReason::PowerOn => {
                presenter.turn_off().expect("turned off");
                presenter.resume().expect("resumed");
            }
            InvalidateReason::Woke => presenter.resume().expect("resumed"),
            _ => {}
        }
        rig.render.invalidate_render_state(reason);
        redrawn_with_the_video_on_its_overlay(&mut rig, video, &format!("{reason:?}"));
    }
}

/// judgment-log 143.2 (J-11012), pinned: a render failure that persists is none the
/// composited retry repairs: each retry fails too, and the ninth failure in a row ends the
/// session as since M1 (J-214).
#[test]
fn a_render_failure_that_persists_still_ends_the_session_at_the_ninth() {
    let mut rig = Rig::with_planes(FakePlanes {
        primary: true,
        overlays: 1,
        cursor: false,
    });
    let video = rig.video((16, 12), (32, 24));
    let (_, first, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert_eq!(planes.overlays.len(), 1);
    rig.flip(first);
    let mut run = FailureRun::default();

    let verdicts: Vec<Verdict> = (1..=9)
        .map(|in_a_row| {
            next_video_frame(&mut rig, video);
            rig.render
                .presenter_mut()
                .chain_mut()
                .fail_next_draw(DrawFailure::Render);
            let failed = rig.try_frame(Capture::None).expect_err("injected");
            assert!(matches!(failed, PresentError::Render(_)), "{failed:?}");
            run.failed(false, in_a_row, now())
        })
        .collect();

    let retry = Verdict::Retry {
        tell_out_of_fds: false,
    };
    assert!(verdicts[..8].iter().all(|&v| v == retry), "{verdicts:?}");
    assert_eq!(verdicts[8], Verdict::StopFailing, "the ninth in a row");
}

/// The video's next frame after a frame that took it onto its overlay (a new path: the
/// render state invalidated): queued without a failure, with the video on the overlay and
/// drawn with the planes allowed; `what` names the take.
fn redrawn_with_the_video_on_its_overlay(rig: &mut Rig, video: ClientSubsurface, what: &str) {
    next_video_frame(rig, video);
    let (_, frame, planes, changed) = rig
        .try_frame(Capture::None)
        .unwrap_or_else(|e| panic!("{what}: the full redraw failed: {e:?}"))
        .unwrap_or_else(|| panic!("{what}: the full redraw queued"));
    assert_eq!(planes.overlays.len(), 1, "{what}: {planes:?}");
    assert_ne!(planes.allowed, PlaneFlags::COMPOSITE, "{what}");
    assert!(!changed, "{what}: the same path");
    rig.flip(frame);
}

/// judgment-log 143.3 (what made the chain frequent on the user's Arc: the plan review's
/// MINOR-2, J-11047): a decorating cursor of the policy's over the video keeps the video off
/// its overlay (the cursor's tile is composited in front of it). Once the tile no longer
/// covers the video, the policy forgetting its cursor (the plain one on its plane) or the
/// pointer moving off the video, the overlay takes the video again (a new path), and the
/// video's next frame redraws the unknown scene in full with the video on its overlay,
/// without a failure. On the Arc, runs of failures began about 150-190 ms after the cursor
/// went to its plane over a Gecko window.
#[test]
fn a_video_taken_again_once_a_cursor_tile_leaves_it_is_redrawn_without_a_failure() {
    use crate::app::cursor::declared::{CursorDeclaration, CursorForm, CursorId, CursorScope};
    use crate::app::policy::images::ImageKey;

    let mut rig = Rig::with_planes(FakePlanes {
        primary: true,
        overlays: 1,
        cursor: true,
    });
    rig.render
        .presenter_mut()
        .chain_mut()
        .check_repair_like_kokewm();
    rig.fixture
        .state_mut()
        .use_cursor_images(Box::new(FakeCursorTheme::with(&["default"])), 24);
    rig.fixture.pointer_at(20.0, 16.0);
    rig.settle();
    rig.show_cursor = true;
    let rgba = vec![0x80; 8 * 8 * 4];
    let key = ImageKey::of(8, 8, 120, &rgba);
    rig.fixture
        .state_mut()
        .restore_policy_images([koke_policy::contract::DeclareImage {
            key: key.as_bytes().to_vec(),
            width: 8,
            height: 8,
            scale120: 120,
            rgba,
        }]);
    let decorate = |rig: &mut Rig| {
        rig.fixture
            .state_mut()
            .declare_policy_cursor(CursorDeclaration {
                id: CursorId(1),
                look: crate::app::cursor::look::Look::Image(key),
                hotspot: koke_policy::contract::Point { x: 0.0, y: 0.0 },
                scope: CursorScope::Everywhere,
                form: CursorForm::Decorate,
                brightness: 1.0,
                live: None,
            })
            .expect("declared");
    };
    rig.show(Fourcc::Argb8888, (W, H));
    let video = rig.subsurface((16, 12), Fourcc::Xrgb8888, (32, 24));
    decorate(&mut rig);

    for (round, leave) in [
        (1, "the policy forgets its cursor"),
        (2, "the pointer moves off"),
    ] {
        rig.play(video, (32, 24));
        let (_, frame, planes, _) = rig.frame(Capture::None).expect("a frame");
        assert_eq!(
            planes.overlays,
            [],
            "round {round}: the tile over the video keeps it composited: {planes:?}"
        );
        rig.flip(frame);
        next_video_frame(&mut rig, video);
        let (_, frame, planes, changed) = rig.frame(Capture::None).expect("a frame");
        assert_eq!(planes.overlays, [], "round {round}: {planes:?}");
        assert!(!changed, "round {round}: still composited");
        rig.flip(frame);

        if round == 1 {
            rig.fixture.state_mut().forget_policy_cursors();
        } else {
            rig.fixture.pointer_at(2.0, 2.0);
            rig.settle();
        }
        next_video_frame(&mut rig, video);
        let (_, taken, planes, changed) = rig.frame(Capture::None).expect("the take");
        assert_eq!(
            planes.overlays.len(),
            1,
            "round {round}: {leave}: the video on its overlay again: {planes:?}"
        );
        assert!(
            changed,
            "round {round}: composited → an overlay: a new path"
        );
        rig.flip(taken);
        redrawn_with_the_video_on_its_overlay(&mut rig, video, &format!("round {round}: {leave}"));

        if round == 1 {
            rig.fixture.pointer_at(20.0, 16.0);
            rig.settle();
            decorate(&mut rig);
        }
    }
}

/// judgment-log 143.3 (the plan review's MINOR-2, J-11047): a capture riding on the output's
/// frames stops the overlay, and its end lets the overlay take the video again (a new path):
/// the video's next frame redraws the unknown scene in full with the video on its overlay,
/// without a failure. On the Arc, overlays came back on every output when a screen cast of
/// three hours ended, ten minutes before the first run of failures.
#[test]
fn a_video_taken_again_once_a_capture_ends_is_redrawn_without_a_failure() {
    let mut rig = Rig::with_planes(FakePlanes {
        primary: true,
        overlays: 1,
        cursor: false,
    });
    rig.render
        .presenter_mut()
        .chain_mut()
        .check_repair_like_kokewm();
    rig.show(Fourcc::Argb8888, (W, H));
    let video = rig.subsurface((16, 12), Fourcc::Xrgb8888, (32, 24));

    for capture in [Capture::NoCursor, Capture::Embedded] {
        rig.play(video, (32, 24));
        let (flags, frame, planes, _) = rig.frame(capture).expect("a frame");
        assert!(!flags.overlay, "{capture:?}: {flags:?}");
        assert_eq!(planes.overlays, [], "{capture:?}: {planes:?}");
        rig.flip(frame);

        next_video_frame(&mut rig, video);
        let (_, taken, planes, changed) = rig.frame(Capture::None).expect("the take");
        assert_eq!(planes.overlays.len(), 1, "{capture:?} ended: {planes:?}");
        assert!(changed, "{capture:?} ended: a new path");
        rig.flip(taken);
        redrawn_with_the_video_on_its_overlay(&mut rig, video, &format!("{capture:?} ended"));
    }
}

/// judgment-log 143.3 (J-1334's invariant as patch 17 changes it: the plan review's MINOR-4,
/// J-11049), pinned: once the video's frames redrew the scene with it on its overlay, the
/// scene is known and cleared (transparent black) under Smithay's stand-in, not the video. A
/// capture that starts then, with no new frame of the video, stops the overlay (the plane
/// policy's rule), so the stand-in leaves and the frame the capture rides is drawn by the
/// renderer with the video where the stand-in cleared: no capture reads the cleared pixels.
#[test]
fn a_capture_of_a_video_on_its_overlay_rides_a_frame_that_draws_the_video() {
    let mut rig = Rig::with_planes(FakePlanes {
        primary: true,
        overlays: 1,
        cursor: false,
    });
    let video = opaque_video_on_its_overlay(&mut rig);
    redrawn_with_the_video_on_its_overlay(&mut rig, video, "the redraw after the take");
    let at = smithay::utils::Rectangle::new((16, 12).into(), (32, 24).into());
    let drawn_before = rig.renderer.frames().len();

    let (flags, frame, planes, changed) = rig.frame(Capture::NoCursor).expect("a frame");

    assert!(!flags.overlay, "{flags:?}");
    assert_eq!(planes.overlays, [], "{planes:?}");
    assert!(changed, "an overlay → composited: a new path");
    let drawn = &rig.renderer.frames()[drawn_before..];
    assert_eq!(drawn.len(), 1, "the frame the capture rides is drawn");
    let ops = &drawn[0].ops;
    assert!(
        ops.iter().any(|op| matches!(
            op,
            RecordedOp::Texture { dst, damage, .. } | RecordedOp::SurfaceColor { dst, damage, .. }
                if *dst == at && damage.iter().any(|d| d.size == at.size)
        )),
        "the video drawn in full: {ops:?}"
    );
    assert!(
        !ops.iter().any(|op| matches!(
            op,
            RecordedOp::Clear { color, .. }
                if *color == smithay::backend::renderer::Color32F::TRANSPARENT
        )),
        "no stand-in clears: {ops:?}"
    );
    rig.flip(frame);
}

/// A capture of the whole output into the compositor's memory, and its receipt.
fn host_capture() -> (CaptureEncode, CaptureReceipt) {
    let (ticket, receipt) = capture_ticket();
    let capture = CaptureEncode {
        dest: CaptureDest::Host {
            image: CaptureImageKey::new(),
            pixels: HostPixels::new(),
            format: HostFormat::Opaque,
        },
        damage: Vec::new(),
        cursor: false,
        since: None,
        force: true,
        news_since: None,
        tone: Default::default(),
        ticket,
    };
    (capture, receipt)
}

/// H1-1 (ADR-010 decision 3): a capture rides the composited frame after the video was taken
/// off its overlay, and that frame fails before it is drawn, so the scene still shows the
/// stand-in's cleared area where the video is. The failed frame answers no capture: the
/// capture is let go unanswered (its sender asks again); the next composited frame draws the
/// video and answers the capture that rides it.
#[test]
fn a_capture_riding_a_frame_that_failed_is_answered_by_a_frame_that_draws_the_video() {
    let mut rig = Rig::with_planes(FakePlanes {
        primary: true,
        overlays: 1,
        cursor: false,
    });
    rig.renderer.keep_captures();
    let video = opaque_video_on_its_overlay(&mut rig);
    redrawn_with_the_video_on_its_overlay(&mut rig, video, "the redraw after the take");
    let at = smithay::utils::Rectangle::new((16, 12).into(), (32, 24).into());
    let (capture, mut receipt) = host_capture();
    rig.render
        .presenter_mut()
        .chain_mut()
        .fail_next_draw(DrawFailure::Render);

    let failed = rig.try_frame_with(Capture::NoCursor, move |scene| {
        scene.captures = vec![capture];
    });

    assert!(matches!(failed, Err(PresentError::Render(_))), "{failed:?}");
    assert!(
        matches!(receipt.take(), Receipt::Dropped),
        "the failed frame answers no capture"
    );
    let (again, mut receipt) = host_capture();
    let drawn_before = rig.renderer.frames().len();
    let (_, frame, planes, _) = rig
        .frame_with(Capture::NoCursor, move |scene| {
            scene.captures = vec![again];
        })
        .expect("a frame");
    assert_eq!(planes.overlays, [], "{planes:?}");
    let drawn = &rig.renderer.frames()[drawn_before..];
    assert_eq!(drawn.len(), 1);
    assert!(
        drawn[0].ops.iter().any(|op| matches!(
            op,
            RecordedOp::Texture { dst, damage, .. } | RecordedOp::SurfaceColor { dst, damage, .. }
                if *dst == at && damage.iter().any(|d| d.size == at.size)
        )),
        "the video drawn in full: {:?}",
        drawn[0].ops
    );
    assert!(
        matches!(receipt.take(), Receipt::Answered(_)),
        "the frame that draws the video answers its capture"
    );
    rig.flip(frame);
}

/// m5a-plan D3's measurement (ADR-028 decision 5: why the candidates are narrowed): the CPU
/// time per frame of the plane decision (the scene's facts, the policy, the candidate
/// offered) and of a whole frame through the render state and the fake chain, with 20
/// windows, the front one fullscreen. The fake chain stands in for Smithay's assignment:
/// Smithay's TEST_ONLY commit per candidate needs KMS, which the S9-1 run measures (the
/// `debug frames` columns). Run by hand:
/// `cargo test -p kokewm-core --release twenty_windows -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement (m5a-plan D3), run by hand"]
fn twenty_windows_cpu_time_of_the_decision_and_the_frame() {
    let mut rig = Rig::new();
    for _ in 0..19 {
        let toplevel = rig.client.create_toplevel().expect("a toplevel");
        rig.fixture.roundtrip(&mut rig.client).expect("a roundtrip");
        let buffer = rig
            .client
            .create_dmabuf(signaled_plane(), DmabufCreate::Immediate)
            .expect("a dmabuf");
        rig.client
            .ack_configure_and_attach_buffer(toplevel, buffer)
            .expect("the buffer commit");
        rig.fixture.roundtrip(&mut rig.client).expect("a roundtrip");
    }
    rig.fixture.settle(&mut [&mut rig.client]).expect("settled");
    const FRAMES: u32 = 1000;
    let facts = output_facts(
        &sdr(),
        ScanoutDepth::Bits8,
        Transform::Normal,
        Capture::None,
        false,
        None,
        None,
    );

    let started = now();
    for _ in 0..FRAMES {
        let mut scene = rig.scene();
        std::hint::black_box(rig.planes.wish(
            &facts,
            &OutputColor::Sdr,
            &mut scene,
            &rig.frame,
            now(),
        ));
    }
    let decision = now().saturating_duration_since(started) / FRAMES;

    let started = now();
    for _ in 0..FRAMES {
        rig.commit();
        if let Some((_, frame, _, _)) = rig.frame(Capture::None) {
            rig.flip(frame);
        }
    }
    let frame = now().saturating_duration_since(started) / FRAMES;
    println!(
        "20 windows: decision {decision:?} per frame; a frame (commit, wish, present, flip) {frame:?}"
    );
}

/// m5a-s9 3.3 (T2): a queued frame's stats line tells what its planes took: the primary
/// plane's path, the client buffers on overlay planes and the overlay candidates offered,
/// and where the cursor showed (on its plane; composited, with the policy's reason; hidden).
#[test]
fn the_stats_line_tells_what_the_planes_took() {
    let mut rig = Rig::new();
    let (_, _, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert_eq!(
        rig.planes.stats_line(&planes),
        PlaneLine {
            primary_scanout: true,
            overlays: (0, 0),
            cursor: CursorLine::Hidden,
        }
    );

    for (cursor_plane, cursor) in [
        (true, CursorLine::Plane),
        (false, CursorLine::Composited("NoPlane")),
    ] {
        let mut rig = Rig::with_planes(FakePlanes {
            primary: true,
            overlays: 0,
            cursor: cursor_plane,
        });
        rig.fixture
            .state_mut()
            .use_cursor_images(Box::new(FakeCursorTheme::with(&["default"])), 24);
        rig.fixture.pointer_at(10.0, 10.0);
        rig.settle();
        rig.show_cursor = true;
        let (_, _, planes, _) = rig.frame(Capture::None).expect("a frame");
        let line = rig.planes.stats_line(&planes);
        assert_eq!(line.cursor, cursor, "cursor plane {cursor_plane}");
        assert_eq!(line.primary_scanout, cursor_plane);
    }

    let mut rig = Rig::with_planes(FakePlanes {
        primary: true,
        overlays: 4,
        cursor: false,
    });
    rig.show(Fourcc::Argb8888, (W, H));
    for (i, size) in (0..).zip([(8, 8), (12, 12), (10, 10), (14, 14), (9, 9)]) {
        let video = rig.subsurface((i * 12, 0), Fourcc::Xrgb8888, size);
        rig.play(video, size);
    }
    let (_, _, planes, _) = rig.frame(Capture::None).expect("a frame");
    let line = rig.planes.stats_line(&planes);
    assert_eq!(line.overlays, (4, 4), "four of the five offered, all taken");
    assert!(!line.primary_scanout);
}

/// m6-plan 4.8 (C2's L2): no client buffer is scanned out on the primary plane of an output a
/// cursor of the policy's shows on (its tile is composited there). A decorating cursor leaves
/// the plain cursor on its plane; a replacing one is composited; with neither, the fullscreen
/// window is on the primary plane again.
#[test]
fn a_cursor_of_the_policys_keeps_the_fullscreen_window_off_the_primary_plane() {
    use crate::app::cursor::declared::{CursorDeclaration, CursorForm, CursorId, CursorScope};
    use crate::app::policy::images::ImageKey;

    let mut rig = Rig::with_planes(FakePlanes {
        primary: true,
        overlays: 0,
        cursor: true,
    });
    rig.fixture
        .state_mut()
        .use_cursor_images(Box::new(FakeCursorTheme::with(&["default"])), 24);
    rig.fixture.pointer_at(10.0, 10.0);
    rig.settle();
    rig.show_cursor = true;
    let rgba = vec![0x80; 8 * 8 * 4];
    let key = ImageKey::of(8, 8, 120, &rgba);
    rig.fixture
        .state_mut()
        .restore_policy_images([koke_policy::contract::DeclareImage {
            key: key.as_bytes().to_vec(),
            width: 8,
            height: 8,
            scale120: 120,
            rgba,
        }]);
    let declare = |rig: &mut Rig, form| {
        rig.fixture
            .state_mut()
            .declare_policy_cursor(CursorDeclaration {
                id: CursorId(1),
                look: crate::app::cursor::look::Look::Image(key),
                hotspot: koke_policy::contract::Point { x: 0.0, y: 0.0 },
                scope: CursorScope::Everywhere,
                form,
                brightness: 1.0,
                live: None,
            })
            .expect("declared");
    };

    declare(&mut rig, CursorForm::Decorate);
    let (flags, frame, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert!(!flags.primary && flags.cursor, "decorating: {flags:?}");
    assert_eq!(planes.primary, PrimaryOutcome::Composited);
    assert_eq!(planes.cursor, CursorOutcome::OnPlane);
    rig.flip(frame);

    declare(&mut rig, CursorForm::Replace);
    let (flags, frame, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert!(!flags.primary && !flags.cursor, "replacing: {flags:?}");
    assert_eq!(planes.primary, PrimaryOutcome::Composited);
    rig.flip(frame);

    rig.fixture.state_mut().forget_policy_cursors();
    let (flags, _, planes, _) = rig.frame(Capture::None).expect("a frame");
    assert!(flags.primary && flags.cursor, "the plain cursor: {flags:?}");
    assert!(
        matches!(planes.primary, PrimaryOutcome::Scanout(_)),
        "{planes:?}"
    );
}

/// m8-plan 3.2's plane rows (J-8615; the user's Q4 (a): a live cursor is composited, never put
/// on the cursor plane): the plane rule reads a live cursor of the policy's as it reads a still
/// one, from the frame's facts of its scene. On the SDR output, an HDR one and one turned by
/// 90°, a live cursor's picture is in the scene for the tile and its wish is the still
/// cursor's of the same form: decorating, the tile keeps the fullscreen window off the primary
/// plane and the plain cursor goes where it would alone (its plane on the SDR output,
/// composited for the HDR encode and for the turn); replacing, the cursor is composited
/// (`Decorated`) on each.
#[test]
fn a_live_cursor_is_on_the_planes_as_a_still_one_on_hdr_and_turned_outputs() {
    use koke_policy::contract::ui::{UiFill, UiLength, UiNode, UiNodeId, UiStyle};
    use koke_policy::contract::{CursorDecl, CursorLive, CursorLook};

    use crate::app::cursor::declared::{CursorDeclaration, CursorForm, CursorId, CursorScope};
    use crate::app::policy::images::ImageKey;
    use crate::output::planes::{CursorPath, CursorReason, CursorWish};

    let mut rig = Rig::with_planes(FakePlanes {
        primary: true,
        overlays: 0,
        cursor: true,
    });
    rig.fixture
        .state_mut()
        .use_cursor_images(Box::new(FakeCursorTheme::with(&["default"])), 24);
    rig.fixture.pointer_at(10.0, 10.0);
    rig.settle();
    rig.show_cursor = true;
    let rgba = vec![0x80; 8 * 8 * 4];
    let key = ImageKey::of(8, 8, 120, &rgba);
    rig.fixture
        .state_mut()
        .restore_policy_images([koke_policy::contract::DeclareImage {
            key: key.as_bytes().to_vec(),
            width: 8,
            height: 8,
            scale120: 120,
            rgba,
        }]);
    // The live tree: a 16 px red box, half transparent while pressed.
    let box_of_16 = UiNode {
        style: Some(UiStyle {
            width: Some(UiLength::Px(16.0)),
            height: Some(UiLength::Px(16.0)),
            fill: Some(UiFill::Solid(0xFF00_00FF)),
            ..UiStyle::default()
        }),
        pressed: Some(UiStyle {
            opacity: Some(0.5),
            ..UiStyle::default()
        }),
        ..UiNode::new(UiNodeId(1))
    };
    let (tree, _) =
        koke_policy::ui::check::cursor_tree(box_of_16, true).expect("the contract takes it");
    let declare = |rig: &mut Rig, form: CursorForm, live: bool| {
        let look = if live {
            CursorLook::Tree(Box::new(tree.clone()))
        } else {
            CursorLook::Image(key.as_bytes().to_vec())
        };
        let decl = CursorDecl {
            look,
            hotspot: koke_policy::contract::Point { x: 0.0, y: 0.0 },
            scope: CursorScope::Everywhere,
            form,
            brightness: 1.0,
            live: live.then_some(CursorLive { buttons: 0 }),
        };
        let cursor = CursorDeclaration::of(CursorId(1), &decl).expect("a look");
        rig.fixture
            .state_mut()
            .declare_policy_cursor(cursor)
            .expect("declared");
    };
    let composited = |reason| CursorWish {
        path: CursorPath::Composited,
        reason,
    };
    let outputs = [
        ("sdr", sdr(), Transform::Normal),
        ("hdr", pq(), Transform::Normal),
        ("turned", sdr(), Transform::_90),
    ];
    for form in [CursorForm::Decorate, CursorForm::Replace] {
        for (output, encode, transform) in &outputs {
            let case = format!("{form:?} on the {output} output");
            let mut read = |live: bool| {
                declare(&mut rig, form, live);
                let mut scene = rig.scene();
                let cursor_plane = rig.render.presenter_mut().cursor_plane();
                let facts = output_facts(
                    encode,
                    ScanoutDepth::Bits8,
                    *transform,
                    Capture::None,
                    false,
                    cursor_plane,
                    None,
                );
                let flags =
                    rig.planes
                        .wish(&facts, &OutputColor::Sdr, &mut scene, &rig.frame, now());
                (
                    (flags.primary, flags.cursor),
                    rig.planes.cursor,
                    scene.scanout.is_some(),
                    scene.cursor_decoration.map(|d| d.replaces),
                )
            };
            let still = read(false);
            let live = read(true);
            assert_eq!(
                live, still,
                "{case}: the live cursor reads as the still one"
            );
            let (flags, cursor, offered, replaces) = live;
            assert_eq!(
                replaces,
                Some(form == CursorForm::Replace),
                "{case}: its picture in the scene"
            );
            assert!(!flags.0 && !offered, "{case}: the primary plane composited");
            let want = match (form, *output) {
                (CursorForm::Replace, _) => composited(CursorReason::Decorated),
                (_, "hdr") => composited(CursorReason::HdrOutput),
                (_, "turned") => composited(CursorReason::Transform),
                _ => CursorWish {
                    path: CursorPath::Plane,
                    reason: CursorReason::Plane,
                },
            };
            assert_eq!(cursor, Some(want), "{case}: the plain cursor");
            assert_eq!(flags.1, want.path == CursorPath::Plane, "{case}");
        }
    }
}

#[test]
fn force_tearing_uses_the_covering_windows_app_id_and_still_requires_a_fresh_buffer() {
    use crate::app::immediate::Immediate;
    use crate::config::VrrImmediatePolicy::{Always, Never};
    let mut rig = Rig::new();
    rig.client.set_app_id(rig.toplevel, "osu!").unwrap();
    rig.commit();
    let mut policy = Immediate::default();
    let grid = koke_timing::Grid::Variable {
        shown: None,
        shortest: std::time::Duration::from_millis(7),
    };
    let check = |rig: &mut Rig, policy: &mut Immediate, mode, expected| {
        let mut scene = rig.scene();
        rig.wish(&mut scene);
        let source = rig
            .planes
            .fullscreen_source(rig.fixture.output_id())
            .unwrap();
        let force = |s: &_| rig.fixture.state().forces_tearing(s);
        assert_eq!(policy.due(grid, mode, now(), force), expected);
        assert_eq!(
            policy.observe(Ok(source), grid, mode, now(), force).is_ok(),
            expected
        );
    };
    check(&mut rig, &mut policy, Always, false);
    rig.commit();
    check(&mut rig, &mut policy, Always, false);
    let config = crate::config::parse("[vrr]\nforce_tearing_for = [\"osu!\"]").unwrap();
    rig.fixture.state_mut().use_config(config);
    check(&mut rig, &mut policy, Always, false);
    rig.commit();
    check(&mut rig, &mut policy, Never, false);
    rig.commit();
    check(&mut rig, &mut policy, Always, true);
    check(&mut rig, &mut policy, Always, false);
    use wayland_protocols::wp::tearing_control::v1::client::wp_tearing_control_v1::PresentationHint;
    let control = rig.client.request_async(rig.toplevel);
    control.set_presentation_hint(PresentationHint::Vsync);
    rig.commit();
    check(&mut rig, &mut policy, Always, true);
    rig.client.set_app_id(rig.toplevel, "other").unwrap();
    rig.commit();
    check(&mut rig, &mut policy, Always, false);
    rig.client.set_app_id(rig.toplevel, "osu!").unwrap();
    rig.commit();
    check(&mut rig, &mut policy, Always, true);
    let child = rig.subsurface((0, 0), Fourcc::Xrgb8888, (W, H));
    check(&mut rig, &mut policy, Always, false);
    let buffer = rig.dmabuf_of(Fourcc::Xrgb8888, (W, H));
    rig.client.attach_subsurface_buffer(child, buffer).unwrap();
    rig.settle();
    check(&mut rig, &mut policy, Always, true);
    rig.fixture.state_mut().use_config(Default::default());
    let buffer = rig.dmabuf_of(Fourcc::Xrgb8888, (W, H));
    rig.client.attach_subsurface_buffer(child, buffer).unwrap();
    rig.settle();
    check(&mut rig, &mut policy, Always, false);
}

#[test]
fn unarmed_reason_follows_the_submitted_surface_and_override() {
    let mut rig = Rig::new();
    rig.immediate = Some(Default::default());
    rig.render
        .presenter_mut()
        .chain_mut()
        .set_async_capable(true);
    rig.client.set_app_id(rig.toplevel, "osu!").unwrap();
    let check = |rig: &mut Rig, expected: &str| {
        rig.commit();
        let (_, id, _, _) = rig.frame(Capture::None).unwrap();
        let queued = rig.render.presenter().last_queued().unwrap();
        assert_eq!(queued.async_reason, expected);
        assert_eq!(queued.armed_async, expected == "accepted");
        rig.flip(id);
    };
    check(&mut rig, "first_buffer");
    check(&mut rig, "no_async_hint");
    rig.fixture
        .state_mut()
        .use_config(crate::config::parse("[vrr]\nforce_tearing_for = [\"osu!\"]").unwrap());
    check(&mut rig, "accepted");
    rig.fixture.state_mut().use_config(Default::default());
    check(&mut rig, "no_async_hint");
}

#[test]
fn immediate_tracks_the_covering_surfaces_own_hint_and_new_buffers() {
    use crate::app::immediate::Immediate;
    use crate::config::VrrImmediatePolicy;
    use koke_timing::Grid;
    let mut rig = Rig::new();
    let mut policy = Immediate::default();
    let fixed = Grid::Fixed {
        shown: None,
        refresh: std::time::Duration::from_millis(16),
    };
    let observe = |rig: &mut Rig, policy: &mut Immediate| {
        let mut scene = rig.scene();
        rig.wish(&mut scene);
        policy.observe(
            rig.planes.fullscreen_source(rig.fixture.output_id()),
            fixed,
            VrrImmediatePolicy::Never,
            now(),
            |_| false,
        )
    };

    assert_eq!(observe(&mut rig, &mut policy), Err("first_buffer"));
    rig.commit();
    assert_eq!(observe(&mut rig, &mut policy), Err("no_async_hint"));
    assert_eq!(
        rig.planes
            .fullscreen_source(crate::input::OutputId(u32::MAX))
            .unwrap_err(),
        "wrong_output"
    );
    rig.commit();
    rig.client.request_async(rig.toplevel);
    rig.client.commit(rig.toplevel).unwrap();
    rig.settle();
    assert!(!policy.due(fixed, VrrImmediatePolicy::Never, now(), |_| false));
    assert_eq!(
        observe(&mut rig, &mut policy),
        Err("buffer_not_permitted"),
        "hint only"
    );
    rig.commit();
    assert!(policy.due(fixed, VrrImmediatePolicy::Never, now(), |_| false));
    assert_eq!(observe(&mut rig, &mut policy).unwrap().owner, rig.root());
    assert_eq!(
        observe(&mut rig, &mut policy),
        Err("no_new_buffer"),
        "same content"
    );
    let child = rig.subsurface((0, 0), Fourcc::Xrgb8888, (W, H));
    assert_eq!(
        observe(&mut rig, &mut policy),
        Err("source_changed"),
        "owner changed"
    );
    rig.commit();
    assert_eq!(
        observe(&mut rig, &mut policy),
        Err("no_new_buffer"),
        "root is hidden"
    );
    let buffer = rig.dmabuf_of(Fourcc::Xrgb8888, (W, H));
    rig.client.attach_subsurface_buffer(child, buffer).unwrap();
    rig.settle();
    assert_eq!(
        observe(&mut rig, &mut policy),
        Err("no_async_hint"),
        "no inherited hint"
    );
    rig.client.request_async(child);
    let buffer = rig.dmabuf_of(Fourcc::Xrgb8888, (W, H));
    rig.client.attach_subsurface_buffer(child, buffer).unwrap();
    rig.settle();
    let request = observe(&mut rig, &mut policy).unwrap();
    assert_eq!(
        request.owner,
        Id::from_wayland_resource(&subsurfaces_of(&rig)[0])
    );
    assert_eq!(
        policy.observe(
            Err("no_fullscreen"),
            fixed,
            VrrImmediatePolicy::Always,
            now(),
            |_| false
        ),
        Err("no_fullscreen")
    );
    rig.commit();
    assert_eq!(
        observe(&mut rig, &mut policy),
        Err("first_buffer"),
        "re-entering fullscreen"
    );
}

#[test]
fn immediate_and_fallback_both_retire_the_previous_buffer_once() {
    use crate::app::immediate::Immediate;
    use crate::config::VrrImmediatePolicy;
    let mut rig = Rig::new();
    let mut policy = Immediate::default();
    let fixed = koke_timing::Grid::Fixed {
        shown: None,
        refresh: std::time::Duration::from_millis(16),
    };
    let request = |rig: &Rig, policy: &mut Immediate| {
        policy.observe(
            rig.planes.fullscreen_source(rig.fixture.output_id()),
            fixed,
            VrrImmediatePolicy::default(),
            now(),
            |_| false,
        )
    };
    rig.client.request_async(rig.toplevel);
    rig.commit();
    let (_, first, _, _) = rig.frame(Capture::None).unwrap();
    assert_eq!(request(&rig, &mut policy), Err("first_buffer"));
    rig.flip(first);
    let mut fallback = false;
    for accepted in [true, false, false, true, true] {
        let shown = rig.buffer;
        rig.commit();
        let due = || policy.due(fixed, VrrImmediatePolicy::Never, now(), |_| false);
        assert!(due(), "fallback must not disable submission eligibility");
        assert_eq!(
            crate::app::immediate::predict_start(fixed, rig.render.presenter().last_queued(), due),
            fallback,
            "use prediction after rejection until a retry succeeds",
        );
        fallback = !accepted;
        let mut scene = rig.scene();
        rig.wish(&mut scene);
        let permit = request(&rig, &mut policy).unwrap();
        let presenter = rig.render.presenter_mut();
        presenter.chain_mut().set_async_capable(true);
        if !accepted {
            presenter.chain_mut().reject_next_async();
        }
        presenter.arm_async_next(permit);
        let (_, id, _, _) = rig.frame(Capture::None).unwrap();
        let queued = rig.render.presenter().last_queued().unwrap();
        assert!(queued.requested_async);
        assert_eq!(queued.async_flip, accepted);
        assert!(!rig.released(shown));
        rig.flip(id);
        assert!(rig.render.presenter_mut().flipped().unwrap().is_none());
        rig.settle();
        assert_eq!(rig.client.dmabuf_releases(shown), 1);
        assert!(!rig.released(rig.buffer));
    }
}

#[test]
fn immediate_prediction_survives_repeated_plane_vetoes_until_an_accepted_retry() {
    use crate::app::immediate::predict_start;
    use crate::output::drm::AsyncFlipRequest;
    let mut rig = Rig::with_planes(FakePlanes {
        primary: true,
        overlays: 1,
        cursor: false,
    });
    let video = opaque_video_on_its_overlay(&mut rig);
    rig.render
        .presenter_mut()
        .chain_mut()
        .set_async_capable(true);
    let fixed = koke_timing::Grid::Fixed {
        shown: None,
        refresh: std::time::Duration::from_millis(16),
    };
    let owner = rig.root();
    let submit = |rig: &mut Rig, overlay: bool, accepted: bool| {
        rig.render.presenter_mut().arm_async_next(AsyncFlipRequest {
            owner: owner.clone(),
        });
        let (_, id, planes, _) = rig.frame(Capture::None).unwrap();
        assert_eq!(!planes.overlays.is_empty(), overlay);
        let queued = rig.render.presenter().last_queued().unwrap();
        assert!(queued.armed_async);
        assert_eq!(
            queued.requested_async, accepted,
            "only compatible requests reach Smithay"
        );
        assert_eq!(queued.async_flip, accepted);
        rig.flip(id);
        assert_eq!(predict_start(fixed, Some(queued), || true), !accepted);
    };
    for _ in 0..2 {
        next_video_frame(&mut rig, video);
        submit(&mut rig, true, false);
    }
    rig.client.unmap_subsurface(video).unwrap();
    rig.commit();
    submit(&mut rig, false, false); // Establish the primary scanout path.
    rig.commit();
    submit(&mut rig, false, true);
}

mod deep_scanout;

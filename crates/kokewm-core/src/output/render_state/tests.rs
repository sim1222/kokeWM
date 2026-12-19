// SPDX-License-Identifier: GPL-3.0-or-later
//! The render state over a fake scene, the recording renderer and the nested presenter on
//! a fake host (L2).

use koke_color::{DisplayLuminance, Nits, OutputColor};
use std::rc::Rc;

use koke_geom::{GlobalLogical, OutputFrame, Point, Rect, Scale120, Size, Transform};
use koke_resource::census::Census;
use koke_resource::retire::GpuPoint;
use smithay::backend::allocator::format::FormatSet;
use smithay::backend::allocator::{Format, Fourcc, Modifier};
use smithay::backend::renderer::Color32F;
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use smithay::utils::{Buffer as BufferCoords, Rectangle};

use super::{
    FrameError, FrameOutcome, InvalidateReason, OutputColorEpoch, OutputRenderState, RENDER_FAILED,
    RenderEpoch,
};
use crate::backend::nested::HostError;
use crate::backend::nested::window::CommitPlan;
use crate::elements::effect::BackdropEffect;
use crate::elements::scene::{
    OverlayKey, SceneBackdrop, SceneCursor, SceneImage, SceneOverlay, SceneSnapshot, SceneSolid,
    SceneWindow,
};
use crate::output::nested::NestedPresenter;
use crate::output::{EncodePlan, OutputPresenter, OutputSceneOps, PresentError};
use crate::testkit::fake_host::{FakeHostSurface, HostRequest};
use crate::testkit::fake_scene::FakeOutputScene;
use crate::testkit::fixture::Fixture;
use crate::testkit::log_capture::{LoggedEvent, capture};
use crate::testkit::memfd::MemfdAllocator;
use crate::testkit::recording::{RecordedOp, RecordingRenderer};

/// The slot count of Smithay's `Swapchain` (`SLOT_CAP`, not exported).
const SLOT_CAP: usize = 4;
const W: i32 = 64;
const H: i32 = 48;

type State = OutputRenderState<FakeOutputScene, NestedPresenter<FakeHostSurface, MemfdAllocator>>;

fn frame(scale: u32) -> OutputFrame {
    OutputFrame::new(
        Point::new(0, 0),
        Size::new(W, H).expect("a valid size"),
        Scale120::from_wire(scale).expect("a valid scale"),
        Transform::Normal,
    )
    .expect("a valid output frame")
}

/// DP-2's HDR10, SDR white at 203 cd/m².
fn pq_color() -> OutputColor {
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

fn pq() -> EncodePlan {
    pq_color().encode_plan()
}

fn scene() -> FakeOutputScene {
    FakeOutputScene::new(Size::new(W, H).expect("a valid size"))
}

fn plan() -> CommitPlan {
    CommitPlan {
        ack: None,
        viewport_dst: koke_geom::Size::new(W, H).expect("a valid size"),
    }
}

/// An output with the mode size at 60 Hz, scale 1.
fn output() -> Output {
    let output = Output::new(
        "render-state-test".into(),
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

/// The nested presenter of `output` on a fake host that takes linear XR24.
fn presenter(output: &Output) -> NestedPresenter<FakeHostSurface, MemfdAllocator> {
    let host = FakeHostSurface::new(FormatSet::from_iter([Format {
        code: Fourcc::Xrgb8888,
        modifier: Modifier::Linear,
    }]));
    NestedPresenter::new(
        host,
        MemfdAllocator::new(),
        (Fourcc::Xrgb8888, vec![Modifier::Linear]),
        output,
        Census::default(),
    )
}

/// A render state at scale 1, its presenter created on the output's mode as the app does.
fn state() -> State {
    OutputRenderState::new(output(), frame(120), scene(), presenter)
}

/// Presents and returns the host commit's buffer and damage, or `None` if skipped.
fn present(
    state: &mut State,
    renderer: &mut RecordingRenderer,
    scene: &SceneSnapshot,
) -> Option<(
    crate::backend::nested::HostBufferId,
    Vec<Rectangle<i32, BufferCoords>>,
)> {
    match state
        .present(renderer, scene, plan())
        .expect("a successful present")
    {
        FrameOutcome::Skipped | FrameOutcome::Captured { .. } => None,
        FrameOutcome::Queued { .. } => match state.presenter_mut().host().requests().last() {
            Some(HostRequest::Commit { id, damage, .. }) => Some((*id, damage.clone())),
            other => panic!("the last request is not a commit: {other:?}"),
        },
    }
}

/// The host releases `id`, and the presenter learns of it.
fn release(state: &mut State, id: crate::backend::nested::HostBufferId) {
    state.presenter_mut().host_mut().release(id);
    state.presenter_mut().released(id);
}

fn full() -> Vec<Rectangle<i32, BufferCoords>> {
    vec![Rectangle::new((0, 0).into(), (W, H).into())]
}

/// Draws the first frame, lets the host release it and checks that nothing is redrawn.
fn steady(state: &mut State, renderer: &mut RecordingRenderer) {
    let empty = SceneSnapshot::default();
    let (id, damage) = present(state, renderer, &empty).expect("the first frame is drawn");
    assert_eq!(damage, full());
    release(state, id);
    assert_eq!(present(state, renderer, &empty), None, "nothing changed");
}

#[test]
fn every_invalidate_reason_forces_full_next_frame_and_bumps_epoch() {
    let reasons = [
        InvalidateReason::Resized,
        InvalidateReason::ScaleChanged,
        InvalidateReason::HostGeometry,
        InvalidateReason::RenderError,
        InvalidateReason::SessionResumed,
        InvalidateReason::ColorChanged,
        InvalidateReason::ColorSwitch,
        InvalidateReason::DeviceRebuilt,
    ];
    for reason in reasons {
        let mut state = state();
        let mut renderer = RecordingRenderer::new();
        steady(&mut state, &mut renderer);
        let epoch = state.epoch();

        state.invalidate_render_state(reason);

        let mut next = epoch;
        next.advance();
        assert_eq!(state.epoch(), next, "{reason:?}");
        assert_eq!(state.scene_mut().invalidations(), 1, "{reason:?}");
        let (_, damage) = present(&mut state, &mut renderer, &SceneSnapshot::default())
            .unwrap_or_else(|| panic!("{reason:?}: the next frame is drawn"));
        assert_eq!(damage, full(), "{reason:?}");
        let last = renderer.frames().last().expect("a recorded frame");
        assert!(
            last.ops.iter().any(|op| matches!(
                op,
                RecordedOp::Clear { at, .. } if at.iter().any(|r| r.size == (W, H).into())
            )),
            "{reason:?}: the whole output is cleared: {:?}",
            last.ops
        );
    }
}

/// Judgment-log 134 (J-10098): the blur epoch (the glasses' kept blurs are kept under it)
/// moves with the render epoch on every invalidation but a new path of the planes: the
/// scene is stale only where a plane showed a client buffer, and no glass reads there (what
/// lies under a glass stays off the overlay planes), so the blurs kept of it stay right.
#[test]
fn the_blur_epoch_moves_with_every_invalidation_but_a_new_plane_path() {
    let reasons = [
        InvalidateReason::Resized,
        InvalidateReason::ScaleChanged,
        InvalidateReason::Moved,
        InvalidateReason::HostGeometry,
        InvalidateReason::RenderError,
        InvalidateReason::SessionResumed,
        InvalidateReason::ColorChanged,
        InvalidateReason::ColorSwitch,
        InvalidateReason::PowerOn,
        InvalidateReason::Woke,
        InvalidateReason::DeviceRebuilt,
        InvalidateReason::PlanePath,
    ];
    for reason in reasons {
        let mut state = state();
        let (render, blurs) = (state.epoch(), state.blur_epoch());
        state.invalidate_render_state(reason);
        let mut next = render;
        next.advance();
        assert_eq!(state.epoch(), next, "{reason:?}: the render epoch moves");
        let mut moved = blurs;
        moved.advance();
        let expected = if reason == InvalidateReason::PlanePath {
            blurs
        } else {
            moved
        };
        assert_eq!(state.blur_epoch(), expected, "{reason:?}");
    }
}

/// ADR-011 decisions 5 and 6: the scene's encode plan and the invalidation it needs change
/// together, with no epoch of their own: one new epoch, and the next frame is drawn in full
/// (the presenter's buffer ages were reset).
#[test]
fn set_color_sets_the_encode_plan_and_invalidates_once() {
    let mut state = state();
    let mut renderer = RecordingRenderer::new();
    steady(&mut state, &mut renderer);
    let epoch = state.epoch();
    assert_eq!(*state.encode(), OutputColor::Sdr.encode_plan());

    state.set_color(&pq_color(), state.color_epoch().next());

    assert_eq!(
        *state.encode(),
        pq(),
        "the render state's plan is the scene's"
    );
    assert_eq!(
        state.scene_mut().encodes(),
        [OutputColor::Sdr.encode_plan(), pq()]
    );
    assert_eq!(state.scene_mut().invalidations(), 1);
    let mut next = epoch;
    next.advance();
    assert_eq!(state.epoch(), next);
    let (_, damage) = present(&mut state, &mut renderer, &SceneSnapshot::default())
        .expect("the next frame is drawn");
    assert_eq!(damage, full());
}

/// ADR-029 decision 39 (m5b-plan 4.2's table of invalidations): the color epoch the
/// output's frames are drawn at goes with the encode plan: a new epoch alone (a new peak of
/// the same encode, a rollback drawn anew) invalidates the render state as a new plan does,
/// once, and the render state draws at it from then on.
#[test]
fn a_new_color_epoch_with_the_same_plan_invalidates_once() {
    let mut state = state();
    let mut renderer = RecordingRenderer::new();
    steady(&mut state, &mut renderer);
    assert_eq!(state.color_epoch(), OutputColorEpoch::default());
    let epoch = state.epoch();
    let sdr = OutputColor::Sdr.encode_plan();
    let next = OutputColorEpoch::default().next();

    state.set_color(&OutputColor::Sdr, next);

    assert_eq!(state.color_epoch(), next);
    assert_eq!(*state.encode(), sdr);
    assert_eq!(state.scene_mut().invalidations(), 1);
    let mut advanced = epoch;
    advanced.advance();
    assert_eq!(state.epoch(), advanced);
    let (_, damage) = present(&mut state, &mut renderer, &SceneSnapshot::default())
        .expect("the next frame is drawn");
    assert_eq!(damage, full(), "drawn whole in the new epoch");
}

/// CP-M5b-0's D-4 (m5b-plan W1): the frames ask the windows they show for the target of
/// the color the render state draws in, set with its encode in one operation: SDR's at
/// first, HDR10's (its peak over its white, in BT.2020) once set, SDR's again.
#[test]
fn the_frames_adapt_to_the_color_set_with_the_encode() {
    let mut state = state();
    assert_eq!(state.adapt_target(), koke_color::AdaptTarget::sdr());
    state.set_color(&pq_color(), state.color_epoch().next());
    assert_eq!(
        state.adapt_target(),
        pq_color().adapt_target().expect("a target")
    );
    assert_eq!(*state.encode(), pq());
    state.set_color(&OutputColor::Sdr, state.color_epoch().next());
    assert_eq!(state.adapt_target(), koke_color::AdaptTarget::sdr());
}

/// The memory imports of `renderer` so far (the overlays' images).
fn imports(renderer: &RecordingRenderer) -> usize {
    renderer
        .resource_ops()
        .iter()
        .filter(|op| matches!(op, RecordedOp::ImportMemory { .. }))
        .count()
}

/// B4 (ADR-021 decision 5): after a device rebuild the output has the new device's scene,
/// encoded with the output's plan; its render state is invalidated once, so the next frame
/// is drawn in full on the new renderer, which imports the cursor image again.
#[test]
fn a_device_rebuild_replaces_the_scene_and_redraws_in_full() {
    let cursor = SceneSnapshot {
        cursor: Some(SceneCursor::Image(SceneImage {
            key: OverlayKey(1),
            pixels: vec![255; 4 * 4 * 4].into(),
            size: Size::new(4, 4).expect("a valid size"),
            loc: Point::new(6.0, 6.0),
        })),
        ..SceneSnapshot::default()
    };
    let mut state = state();
    state.set_color(&pq_color(), state.color_epoch().next());
    let mut old = RecordingRenderer::new();
    let (id, _) = present(&mut state, &mut old, &cursor).expect("the first frame");
    release(&mut state, id);
    assert_eq!(present(&mut state, &mut old, &cursor), None, "settled");
    let epoch = state.epoch();

    state.rebuild_device(scene());

    let mut next = epoch;
    next.advance();
    assert_eq!(state.epoch(), next, "one invalidation");
    assert_eq!(state.scene_mut().invalidations(), 1, "of the new scene");
    assert_eq!(state.scene_mut().encodes(), [pq()], "the output's plan");
    let mut new = RecordingRenderer::new();
    let (_, damage) = present(&mut state, &mut new, &cursor).expect("the next frame is drawn");
    assert_eq!(damage, full());
    assert_eq!(imports(&new), 1, "the cursor image, on the new renderer");
    assert_eq!(imports(&old), 1);
}

/// A reconfigure changes the mode, not the color: the new scene encodes with the plan of
/// the last `set_color`, as the connector and the scanout depth stay.
#[test]
fn reconfigure_gives_the_new_scene_the_encode_plan() {
    let mut state = state();
    state.set_color(&pq_color(), state.color_epoch().next());

    state.reconfigure(frame(240), scene(), InvalidateReason::ScaleChanged);

    assert_eq!(state.scene_mut().encodes(), [pq()]);
}

/// The render state's plan is the one its scene encodes with from the start: `new` gives
/// the scene the SDR plan, over a plan the scene was given before.
#[test]
fn new_gives_the_scene_the_render_states_plan() {
    let mut scene = scene();
    scene.set_encode(&pq());

    let mut state = OutputRenderState::new(output(), frame(120), scene, presenter);

    assert_eq!(
        state.scene_mut().encodes(),
        [pq(), OutputColor::Sdr.encode_plan()]
    );
    assert_eq!(state.scene_mut().invalidations(), 0);
}

#[test]
fn scale_change_without_size_change_invalidates() {
    let mut state = state();
    let mut renderer = RecordingRenderer::new();
    steady(&mut state, &mut renderer);

    state.reconfigure(frame(240), scene(), InvalidateReason::ScaleChanged);

    assert_eq!(
        state.output().current_scale().fractional_scale(),
        2.0,
        "the output shows the new scale"
    );
    assert_eq!(
        state.output().current_mode().map(|m| m.size),
        Some((W, H).into()),
        "the mode is unchanged"
    );
    assert_eq!(state.epoch().get(), 1);
    let (_, damage) = present(&mut state, &mut renderer, &SceneSnapshot::default())
        .expect("the next frame is drawn");
    assert_eq!(damage, full());
}

#[test]
fn reconfigure_to_a_new_mode_resizes_the_host_buffers() {
    let mut state = state();
    let mut renderer = RecordingRenderer::new();
    steady(&mut state, &mut renderer);
    let (w, h) = (32, 24);
    let size = Size::new(w, h).expect("a valid size");
    let smaller = OutputFrame::new(
        Point::new(0, 0),
        size,
        Scale120::from_wire(120).expect("a valid scale"),
        Transform::Normal,
    )
    .expect("a valid output frame");

    state.reconfigure(
        smaller,
        FakeOutputScene::new(size),
        InvalidateReason::Resized,
    );
    let (id, damage) = present(&mut state, &mut renderer, &SceneSnapshot::default())
        .expect("the next frame is drawn");

    assert_eq!(damage, vec![Rectangle::new((0, 0).into(), (w, h).into())]);
    let buffer = state
        .presenter_mut()
        .host()
        .buffer(id)
        .expect("a live buffer")
        .clone();
    assert_eq!(
        smithay::backend::allocator::Buffer::size(&buffer),
        (w, h).into()
    );
    let last = renderer.frames().last().expect("a recorded frame");
    assert_eq!(last.output_size, (w, h).into());
}

/// A presenter that can fail to be built (KMS tests its first commit) is built from the
/// render state's own output, which already shows the frame; its error is handed back, and
/// the output's clones keep showing the frame.
#[test]
fn try_new_builds_the_presenter_from_its_own_output_and_passes_the_error() {
    let given = output();
    let mut seen = None;
    let mut state: State = OutputRenderState::try_new(given.clone(), frame(240), scene(), |o| {
        seen = Some((o.clone(), o.current_scale().fractional_scale()));
        Ok::<_, &str>(presenter(o))
    })
    .expect("the presenter is built");

    let (seen, scale) = seen.expect("the presenter was built from an output");
    assert_eq!(seen, given, "the presenter's output is the one handed over");
    assert_eq!(*state.output(), given, "the render state keeps it");
    assert_eq!(
        scale, 2.0,
        "the output shows the frame before the presenter is built"
    );
    let kept = state.output().clone();
    assert!(state.presenter_mut().follows(&kept));

    let global = output();
    let failed: Result<State, &str> =
        OutputRenderState::try_new(global.clone(), frame(240), scene(), |_| {
            Err("no scanout buffer")
        });
    assert_eq!(failed.err(), Some("no scanout buffer"));
    assert_eq!(
        global.current_scale().fractional_scale(),
        2.0,
        "a clone made before the failure still shows the frame"
    );
}

#[test]
fn only_the_current_mode_is_advertised() {
    let mut state = state();
    for (w, h) in [(32, 24), (40, 30), (50, 20), (32, 24)] {
        let size = Size::new(w, h).expect("a valid size");
        let frame = OutputFrame::new(
            Point::new(0, 0),
            size,
            Scale120::from_wire(120).expect("a valid scale"),
            Transform::Normal,
        )
        .expect("a valid output frame");
        state.reconfigure(frame, FakeOutputScene::new(size), InvalidateReason::Resized);

        let output = state.output();
        let current = output.current_mode().expect("a current mode");
        assert_eq!(current.size, (w, h).into());
        assert_eq!(output.modes(), vec![current], "after resizing to {w}x{h}");
        assert_eq!(output.preferred_mode(), Some(current));
    }
}

/// `wl_output` and xdg-output clients see the render state's frame: its mode (the only one,
/// and preferred), fractional scale, transform and position, also after a reconfigure to
/// an offset, rotated and fractional frame.
#[test]
fn the_frame_is_shown_on_the_output() {
    let mut state = state();
    let size = Size::new(690, 345).expect("a valid size");
    let frame = OutputFrame::new(
        Point::new(100, 50),
        size,
        Scale120::from_wire(368).expect("a valid scale"),
        Transform::_90,
    )
    .expect("a valid output frame");

    state.reconfigure(frame, FakeOutputScene::new(size), InvalidateReason::Resized);

    let output = state.output();
    let mode = Mode {
        size: (690, 345).into(),
        refresh: 60_000,
    };
    assert_eq!(output.current_mode(), Some(mode));
    assert_eq!(output.modes(), vec![mode]);
    assert_eq!(output.preferred_mode(), Some(mode));
    assert_eq!(output.current_scale().fractional_scale(), 368.0 / 120.0);
    assert_eq!(output.current_transform(), smithay::utils::Transform::_90);
    assert_eq!(output.current_location(), (100, 50).into());
}

/// C9: every render failure invalidates the render state. (Smithay forgets its own damage
/// state on any render error too, so the next frame's damage cannot tell; the epoch and
/// the scene's invalidations can.)
#[test]
fn any_render_error_invalidates_the_render_state() {
    let mut state = state();
    let mut renderer = RecordingRenderer::new();
    renderer.fail_next_finish();

    let err = state
        .present(&mut renderer, &SceneSnapshot::default(), plan())
        .expect_err("the finish fails");

    assert!(
        matches!(err.error, PresentError::Render(_)),
        "{:?}",
        err.error
    );
    assert_eq!(state.epoch(), RenderEpoch(1), "a render error invalidates");
    assert_eq!(state.scene_mut().invalidations(), 1);
    assert!(
        present(&mut state, &mut renderer, &SceneSnapshot::default()).is_some(),
        "the next frame is drawn"
    );
}

/// H1-7: the render state leaves the log of a render failure to its caller, which tells a
/// failure for want of fds at DEBUG on the TTY (J-10122): five failures in a row log no
/// [`RENDER_FAILED`] line, and each still invalidates the render state.
#[test]
fn the_render_state_leaves_the_log_of_a_render_failure_to_its_caller() {
    let mut state = state();
    let mut renderer = RecordingRenderer::new();

    let ((), log) = capture(|| {
        for _ in 0..5 {
            renderer.fail_next_finish();
            let err = state
                .present(&mut renderer, &SceneSnapshot::default(), plan())
                .expect_err("the finish fails");
            assert!(
                matches!(err.error, PresentError::Render(_)),
                "{:?}",
                err.error
            );
        }
    });

    assert_eq!(log.lines(RENDER_FAILED), Vec::<&LoggedEvent>::new());
    assert_eq!(state.epoch(), RenderEpoch(5), "each invalidates");
}

#[test]
fn other_present_errors_do_not_invalidate() {
    let mut state = state();
    let mut renderer = RecordingRenderer::new();
    let empty = SceneSnapshot::default();
    let assert_not_invalidated = |state: &mut State, what: &str| {
        assert_eq!(state.epoch(), RenderEpoch(0), "{what}");
        assert_eq!(state.scene_mut().invalidations(), 0, "{what}");
    };

    state.presenter_mut().host_mut().fail_next_commit();
    let err = state
        .present(&mut renderer, &empty, plan())
        .expect_err("the host commit fails");
    assert!(
        matches!(err.error, PresentError::Undelivered { .. }),
        "{:?}",
        err.error
    );
    assert_not_invalidated(&mut state, "host");

    for _ in 0..SLOT_CAP {
        assert!(present(&mut state, &mut renderer, &empty).is_some());
    }
    let err = state
        .present(&mut renderer, &empty, plan())
        .expect_err("the host holds every buffer");
    assert!(
        matches!(err.error, PresentError::SwapchainExhausted),
        "{:?}",
        err.error
    );
    assert_not_invalidated(&mut state, "exhausted");

    // The memfd allocator refuses empty buffers, which the chain allocates for an empty mode.
    state.output().change_current_state(
        Some(Mode {
            size: (0, H).into(),
            refresh: 60_000,
        }),
        None,
        None,
        None,
    );
    let err = state
        .present(&mut renderer, &empty, plan())
        .expect_err("the allocation fails");
    assert!(
        matches!(err.error, PresentError::Allocate(_)),
        "{:?}",
        err.error
    );
    assert_not_invalidated(&mut state, "allocation");
}

#[test]
fn submitted_frame_returns_point_and_client_buffers() {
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
    let snapshot = SceneSnapshot {
        windows: vec![SceneWindow {
            window,
            loc: Point::new(4.0, 2.0),
            decoration: None,
            visual: None,
            layer: None,
            crossfade: None,
        }],
        ..SceneSnapshot::default()
    };
    let mut state = state();
    let mut renderer = RecordingRenderer::new();

    let outcome = state
        .present(&mut renderer, &snapshot, plan())
        .expect("a successful present");

    let FrameOutcome::Queued {
        frame:
            crate::output::PresentedFrame {
                gpu_work: Some(point),
                ..
            },
        client_buffers,
        ..
    } = outcome
    else {
        panic!("the first frame is submitted: {outcome:?}");
    };
    assert_eq!(point, GpuPoint::new(1));
    assert_eq!(client_buffers.len(), 1, "the window's one buffer");
    let frame = renderer.frames().last().expect("a recorded frame");
    assert!(
        frame
            .ops
            .iter()
            .any(|op| matches!(op, RecordedOp::Texture { dst, .. } if dst.loc == (4, 2).into())),
        "the window is drawn at its position: {:?}",
        frame.ops
    );
}

/// The windows of a fixture client that maps `count` toplevels, and the fixture.
fn mapped_windows(
    count: usize,
) -> (
    Fixture,
    crate::testkit::client::TestClient,
    Vec<smithay::desktop::Window>,
) {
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

/// CT-7: a window that cannot be placed is left out; the frame and the other windows are
/// still presented, and nothing is invalidated.
#[test]
fn a_window_that_cannot_be_placed_is_left_out_of_the_frame() {
    let (_fixture, _client, windows) = mapped_windows(2);
    let snapshot = SceneSnapshot {
        windows: vec![
            SceneWindow {
                window: windows[0].clone(),
                loc: Point::new(f64::INFINITY, 0.0),
                decoration: None,
                visual: None,
                layer: None,
                crossfade: None,
            },
            SceneWindow {
                window: windows[1].clone(),
                loc: Point::new(4.0, 2.0),
                decoration: None,
                visual: None,
                layer: None,
                crossfade: None,
            },
        ],
        ..SceneSnapshot::default()
    };
    let mut state = state();
    let mut renderer = RecordingRenderer::new();

    let outcome = state
        .present(&mut renderer, &snapshot, plan())
        .expect("the frame is presented");

    let FrameOutcome::Queued { client_buffers, .. } = outcome else {
        panic!("the first frame is submitted: {outcome:?}");
    };
    assert_eq!(client_buffers.len(), 1, "only the placed window is drawn");
    assert_eq!(state.epoch().get(), 0, "nothing is invalidated");
}

/// CT-6: a failure after the submit hands back the frame's point and client buffers.
#[test]
fn a_frame_the_host_did_not_take_hands_back_its_point_and_buffers() {
    let (_fixture, _client, windows) = mapped_windows(1);
    let snapshot = SceneSnapshot {
        windows: vec![SceneWindow {
            window: windows[0].clone(),
            loc: Point::new(0.0, 0.0),
            decoration: None,
            visual: None,
            layer: None,
            crossfade: None,
        }],
        ..SceneSnapshot::default()
    };
    let mut state = state();
    let mut renderer = RecordingRenderer::new();
    state.presenter_mut().host_mut().fail_next_commit();

    let err = state
        .present(&mut renderer, &snapshot, plan())
        .expect_err("the host commit fails");

    assert_eq!(err.hold_point(GpuPoint::new(0)), Some(GpuPoint::new(1)));
    assert_eq!(err.client_buffers.len(), 1);
}

/// CT-6: the client buffers of a failed frame are held until the frame's own point, or the
/// device's latest submission when the failure may follow a submit whose point is lost;
/// failures before any submit hold nothing.
#[test]
fn a_failed_frame_holds_its_buffers_until_the_gpu_may_be_done() {
    let latest = GpuPoint::new(9);
    let hold = |error| {
        FrameError {
            error,
            client_buffers: Vec::new(),
        }
        .hold_point(latest)
    };
    let undelivered = PresentError::Undelivered {
        point: GpuPoint::new(4),
        error: HostError::UnprobedFormat,
    };
    assert_eq!(hold(undelivered), Some(GpuPoint::new(4)));
    assert_eq!(hold(PresentError::Render("x".into())), Some(latest));
    assert_eq!(hold(PresentError::NonExportableRenderFence), Some(latest));
    assert_eq!(hold(PresentError::Kms("x".into())), Some(latest));
    assert_eq!(hold(PresentError::SwapchainExhausted), None);
    assert_eq!(
        hold(PresentError::Allocate(std::io::Error::other("x"))),
        None
    );
    assert_eq!(hold(PresentError::Host(HostError::UnprobedFormat)), None);
}

fn logical(x: f64, y: f64, w: f64, h: f64) -> Rect<f64, GlobalLogical> {
    Rect::new(Point::new(x, y), Size::new(w, h).expect("a valid size")).expect("a rect")
}

/// An inverting backdrop over a corner of an opaque background, both overlays.
fn effect_scene() -> SceneSnapshot {
    SceneSnapshot {
        overlays: vec![
            SceneOverlay::Backdrop(SceneBackdrop {
                key: OverlayKey(1),
                rect: logical(8.0, 8.0, 16.0, 16.0),
                effect: BackdropEffect::Invert,
            }),
            SceneOverlay::Solid(SceneSolid {
                key: OverlayKey(2),
                rect: logical(0.0, 0.0, f64::from(W), f64::from(H)),
                color: Color32F::new(0.25, 0.5, 0.75, 1.0),
            }),
        ],
        ..SceneSnapshot::default()
    }
}

/// The captures of the renderer's last frame.
fn captures(renderer: &RecordingRenderer) -> usize {
    renderer
        .frames()
        .last()
        .expect("a recorded frame")
        .ops
        .iter()
        .filter(|op| matches!(op, RecordedOp::CaptureBackdrop { .. }))
        .count()
}

/// ADR-011 decision 6 with the overlays as elements: an invalidated output (here at its
/// buffer ages and on a new scene) captures its backdrops again, in a frame drawn in full.
/// Smithay alone would draw the old capture (nothing under the effect changed).
#[test]
fn an_invalidated_output_captures_its_backdrops_again() {
    type Invalidation = (&'static str, fn(&mut State));
    let invalidations: [Invalidation; 2] = [
        ("invalidate", |s| {
            s.invalidate_render_state(InvalidateReason::SessionResumed);
        }),
        ("reconfigure", |s| {
            s.reconfigure(frame(120), scene(), InvalidateReason::Resized);
        }),
    ];
    for (what, invalidate) in invalidations {
        let mut state = state();
        let mut renderer = RecordingRenderer::new();
        let scene = effect_scene();
        let (id, _) = present(&mut state, &mut renderer, &scene).expect("the first frame");
        assert_eq!(captures(&renderer), 1, "{what}: the first frame captures");
        release(&mut state, id);
        assert_eq!(present(&mut state, &mut renderer, &scene), None, "{what}");

        invalidate(&mut state);
        let (_, damage) = present(&mut state, &mut renderer, &scene)
            .unwrap_or_else(|| panic!("{what}: the next frame is drawn"));

        assert_eq!(damage, full(), "{what}");
        assert_eq!(
            captures(&renderer),
            1,
            "{what}: the backdrop is captured again"
        );
    }
}

/// Plan 4.5: the overlays are drawn over the windows and the cursor over the overlays (the
/// damage tracker draws back to front); only the window's buffer is held for the frame.
#[test]
fn overlays_cover_the_windows_and_the_cursor_covers_them() {
    let (_fixture, _client, windows) = mapped_windows(1);
    let pixels: Rc<[u8]> = vec![255; 4 * 4 * 4].into();
    let snapshot = SceneSnapshot {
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
            loc: Point::new(0.0, 0.0),
            decoration: None,
            visual: None,
            layer: None,
            crossfade: None,
        }],
        layers: Vec::new(),
        fullscreen: 0,
        overlays: vec![SceneOverlay::Solid(SceneSolid {
            key: OverlayKey(1),
            rect: logical(4.0, 4.0, 8.0, 8.0),
            color: Color32F::new(0.5, 0.5, 0.5, 1.0),
        })],
        cursor: Some(SceneCursor::Image(SceneImage {
            key: OverlayKey(2),
            pixels,
            size: Size::new(4, 4).expect("a valid size"),
            loc: Point::new(6.0, 6.0),
        })),
        lock: None,
        drag_icon: None,
        ime_popups: Vec::new(),
        snap_preview: None,
        captures: Vec::new(),
        effects: Default::default(),
        fade: None,
        overview: None,
    };
    let mut state = state();
    let mut renderer = RecordingRenderer::new();

    let outcome = state
        .present(&mut renderer, &snapshot, plan())
        .expect("a successful present");

    let FrameOutcome::Queued { client_buffers, .. } = outcome else {
        panic!("the first frame is submitted: {outcome:?}");
    };
    assert_eq!(client_buffers.len(), 1, "the window's buffer only");
    let ops = &renderer.frames().last().expect("a recorded frame").ops;
    let position = |what: &str, found: &dyn Fn(&RecordedOp) -> bool| {
        ops.iter()
            .position(found)
            .unwrap_or_else(|| panic!("{what} is drawn: {ops:?}"))
    };
    let window = position(
        "the window",
        &|op| matches!(op, RecordedOp::Texture { texture, .. } if texture.size() != (4, 4).into()),
    );
    let solid = position(
        "the overlay",
        &|op| matches!(op, RecordedOp::Solid { dst, .. } if *dst == Rectangle::new((4, 4).into(), (8, 8).into())),
    );
    let cursor = position("the cursor", &|op| {
        matches!(op, RecordedOp::Texture { texture, dst, .. }
            if texture.size() == (4, 4).into() && dst.loc == (6, 6).into())
    });
    assert!(window < solid && solid < cursor, "{ops:?}");
}

/// The pixels of `rects` (absolute, or relative to `at`).
fn pixels_of(
    rects: &[Rectangle<i32, smithay::utils::Physical>],
    at: smithay::utils::Point<i32, smithay::utils::Physical>,
) -> std::collections::BTreeSet<(i32, i32)> {
    rects
        .iter()
        .flat_map(|r| {
            let (x0, y0) = (at.x + r.loc.x, at.y + r.loc.y);
            (y0..y0 + r.size.h).flat_map(move |y| (x0..x0 + r.size.w).map(move |x| (x, y)))
        })
        .collect()
}

/// The cursor's draws of a recorded frame: its region, and the operations between its
/// `BeginCursor` and `EndCursor`.
struct RecordedCursor {
    region: Rectangle<i32, smithay::utils::Physical>,
    ops: Vec<RecordedOp>,
}

/// What a recorded frame draws: the pixels of the scene outside the cursor's draws, and the
/// cursor's draws.
struct SceneAndCursors {
    scene: std::collections::BTreeSet<(i32, i32)>,
    cursors: Vec<RecordedCursor>,
}

/// Splits `ops` into what they draw on the scene and the cursor's draws.
fn scene_and_cursor_ops(ops: &[RecordedOp]) -> SceneAndCursors {
    let mut drawn = SceneAndCursors {
        scene: std::collections::BTreeSet::new(),
        cursors: Vec::new(),
    };
    let mut open: Option<RecordedCursor> = None;
    for op in ops {
        match op {
            RecordedOp::BeginCursor { region } => {
                assert!(open.is_none(), "a cursor inside a cursor: {ops:?}");
                open = Some(RecordedCursor {
                    region: *region,
                    ops: Vec::new(),
                });
            }
            RecordedOp::EndCursor => {
                drawn.cursors.push(open.take().expect("a cursor begun"));
            }
            op if open.is_some() => open.as_mut().expect("open").ops.push(op.clone()),
            RecordedOp::Clear { at, .. } => drawn.scene.extend(pixels_of(at, (0, 0).into())),
            RecordedOp::Solid { dst, damage, .. } | RecordedOp::Texture { dst, damage, .. } => {
                drawn.scene.extend(pixels_of(damage, dst.loc));
            }
            other => panic!("unexpected {other:?}"),
        }
    }
    assert!(open.is_none(), "a cursor not ended: {ops:?}");
    drawn
}

/// m3-plan C0 (ADR-010 decision 7): the cursor is drawn into its tile, never on the scene,
/// and a move of the cursor alone redraws the scene only in the cursor's old and new
/// rectangles: the host's damage is those two, and the cursor's image is drawn whole at its
/// new place, inside the cursor's draws.
#[test]
fn a_cursor_only_move_redraws_only_the_cursor_rectangles() {
    let (_fixture, _client, windows) = mapped_windows(1);
    let pixels: Rc<[u8]> = vec![255; 4 * 4 * 4].into();
    let snapshot = |x: f64| SceneSnapshot {
        windows: vec![SceneWindow {
            window: windows[0].clone(),
            loc: Point::new(0.0, 0.0),
            decoration: None,
            visual: None,
            layer: None,
            crossfade: None,
        }],
        cursor: Some(SceneCursor::Image(SceneImage {
            key: OverlayKey(2),
            pixels: Rc::clone(&pixels),
            size: Size::new(4, 4).expect("a valid size"),
            loc: Point::new(x, 6.0),
        })),
        ..SceneSnapshot::default()
    };
    let mut state = state();
    let mut renderer = RecordingRenderer::new();
    let (id, _) = present(&mut state, &mut renderer, &snapshot(6.0)).expect("the first frame");
    release(&mut state, id);
    assert_eq!(
        present(&mut state, &mut renderer, &snapshot(6.0)),
        None,
        "settled"
    );

    let (_, damage) =
        present(&mut state, &mut renderer, &snapshot(20.0)).expect("the move is drawn");

    let old = Rectangle::new((6, 6).into(), (4, 4).into());
    let new = Rectangle::new((20, 6).into(), (4, 4).into());
    let both = pixels_of(&[old, new], (0, 0).into());
    let damage: Vec<Rectangle<i32, smithay::utils::Physical>> = damage
        .iter()
        .map(|r| Rectangle::new((r.loc.x, r.loc.y).into(), (r.size.w, r.size.h).into()))
        .collect();
    assert_eq!(pixels_of(&damage, (0, 0).into()), both, "the host's damage");
    for (index, frame) in renderer.frames().iter().enumerate() {
        let drawn = scene_and_cursor_ops(&frame.ops);
        let [cursor] = &drawn.cursors[..] else {
            panic!("frame {index}: one cursor: {:?}", frame.ops);
        };
        let at = if index == 0 { old } else { new };
        assert_eq!(cursor.region, at, "frame {index}");
        let [
            RecordedOp::Texture {
                texture,
                dst,
                damage,
                ..
            },
        ] = &cursor.ops[..]
        else {
            panic!("frame {index}: the cursor's image: {:?}", cursor.ops);
        };
        assert_eq!(texture.size(), (4, 4).into(), "frame {index}");
        assert_eq!(*dst, at, "frame {index}");
        assert_eq!(
            *damage,
            [Rectangle::from_size(at.size)],
            "frame {index}: whole"
        );
        if index == 1 {
            assert_eq!(
                drawn.scene, both,
                "the scene is redrawn where the cursor was and is"
            );
        }
    }
    assert_eq!(renderer.frames().len(), 2);
}

/// m6-plan 4.6 and 4.12 (X5): the capture indicator's badge is drawn on the scanout alone
/// (one `Scanout` operation, nothing of it on the scene), whole in the frame that shows it,
/// whose damage is its place (the scene redrawn under it); a frame that changes nothing
/// draws nothing; and the frame that takes it away damages that place again, the scene
/// redrawn there without it (its last capture ended).
#[test]
fn the_capture_indicator_is_drawn_on_the_scanout_and_comes_and_goes_as_damage() {
    use crate::elements::effect::{RoundedArea, SdfShape};
    use crate::elements::scene::SceneIndicator;
    use smithay::backend::renderer::element::Id;

    let badge = SceneIndicator {
        id: Id::new(),
        center: Point::new(40.0, 20.0),
        radius: 12.0,
        color: Color32F::new(0.9, 0.1, 0.1, 1.0),
    };
    let with = SceneSnapshot {
        indicator: Some(badge),
        ..SceneSnapshot::default()
    };
    let without = SceneSnapshot::default();
    let reach = Rectangle::new((27, 7).into(), (26, 26).into());
    let host_damage = |damage: Vec<Rectangle<i32, BufferCoords>>| {
        let damage: Vec<Rectangle<i32, smithay::utils::Physical>> = damage
            .iter()
            .map(|r| Rectangle::new((r.loc.x, r.loc.y).into(), (r.size.w, r.size.h).into()))
            .collect();
        pixels_of(&damage, (0, 0).into())
    };
    let scanout_ops = |ops: &[RecordedOp]| -> Vec<RecordedOp> {
        ops.iter()
            .filter(|op| matches!(op, RecordedOp::Scanout { .. }))
            .cloned()
            .collect()
    };
    let mut state = state();
    let mut renderer = RecordingRenderer::new();
    steady(&mut state, &mut renderer);

    let (id, damage) = present(&mut state, &mut renderer, &with).expect("the badge is drawn");
    assert_eq!(host_damage(damage), pixels_of(&[reach], (0, 0).into()));
    let frame = renderer.frames().last().expect("a frame");
    let [
        RecordedOp::Scanout {
            shape: SdfShape::Fill { area, color },
            dst,
            damage,
        },
    ] = &scanout_ops(&frame.ops)[..]
    else {
        panic!("one shape on the scanout: {:?}", frame.ops);
    };
    let expected: RoundedArea = RoundedArea {
        rect: Rect::from_edges(28.0, 8.0, 52.0, 32.0).unwrap(),
        radii: crate::elements::effect::Radii([12.0; 4]),
    };
    assert_eq!(*area, expected);
    assert_eq!(*color, Color32F::new(0.9, 0.1, 0.1, 1.0));
    assert_eq!(*dst, reach);
    assert_eq!(*damage, [Rectangle::from_size(reach.size)], "whole");
    assert!(
        frame
            .ops
            .iter()
            .all(|op| matches!(op, RecordedOp::Clear { .. } | RecordedOp::Scanout { .. })),
        "the scene under it, cleared, and the badge alone: {:?}",
        frame.ops
    );
    release(&mut state, id);
    assert_eq!(present(&mut state, &mut renderer, &with), None, "settled");

    let frames = renderer.frames().len();
    let (_, damage) = present(&mut state, &mut renderer, &without).expect("the badge goes");
    assert_eq!(host_damage(damage), pixels_of(&[reach], (0, 0).into()));
    assert_eq!(renderer.frames().len(), frames + 1);
    let frame = renderer.frames().last().expect("a frame");
    assert!(scanout_ops(&frame.ops).is_empty(), "{:?}", frame.ops);
    assert!(
        frame
            .ops
            .iter()
            .any(|op| matches!(op, RecordedOp::Clear { .. })),
        "the scene is drawn again under where it was: {:?}",
        frame.ops
    );
}

/// J-5335, J-5350: the render state tells its scene's glass table at its render epoch, so a
/// frame dropped before its submit by a render error (which invalidates) gives the glasses of
/// the next frame another table, and their commits ask Smithay to blur them again; a frame
/// drawn, or an error that does not invalidate, keeps it.
#[test]
fn the_glass_table_is_the_scene_s_at_the_render_epoch() {
    use crate::app::effects::OutputGlasses as _;
    let mut state = state();
    let mut renderer = RecordingRenderer::new();
    let first = state.backdrop_table();
    assert!(present(&mut state, &mut renderer, &SceneSnapshot::default()).is_some());
    assert_eq!(state.backdrop_table(), first, "a frame drawn keeps it");
    state.presenter_mut().host_mut().fail_next_commit();
    let _ = state.present(&mut renderer, &SceneSnapshot::default(), plan());
    assert_eq!(
        state.backdrop_table(),
        first,
        "an error that does not invalidate"
    );
    renderer.fail_next_finish();
    let _ = state.present(&mut renderer, &SceneSnapshot::default(), plan());
    let after = state.backdrop_table();
    assert_ne!(after, first, "a render error gives another");
    state.reconfigure(frame(240), scene(), InvalidateReason::ScaleChanged);
    assert_ne!(
        state.backdrop_table(),
        after,
        "a replaced scene gives another"
    );
}

#[test]
fn same_size_pq_changes_force_full_damage_for_all_xr30_capture_points() {
    use crate::capture::CaptureHistory;
    use crate::vk_smithay::coverage;
    use koke_render::EncodeDamage;
    use koke_render::history::SceneContents;

    let mut state = state();
    let mut renderer = RecordingRenderer::new();
    state.set_color(&pq_color(), state.color_epoch().next());
    steady(&mut state, &mut renderer);
    let mut changes = CaptureHistory::new();
    let OutputColor::Hdr10 { mut display, .. } = pq_color() else {
        unreachable!();
    };

    for (white, peak, plan_changed) in [(160., 1107.1, true), (160., 1200., false)] {
        let older_buffer = changes.now();
        changes.push(EncodeDamage::Partial(vec![
            Rect::from_edges(0, 0, 2, 2).unwrap(),
        ]));
        let image = changes.now();
        changes.push(EncodeDamage::Partial(vec![
            Rect::from_edges(2, 2, 4, 4).unwrap(),
        ]));
        let latest = changes.now();
        let invalidations = state.scene_mut().invalidations();
        display.peak = Nits::new(peak).unwrap();
        let color = OutputColor::Hdr10 {
            reference_white: Nits::new(white).unwrap(),
            display,
        };
        let old = *state.encode();
        state.set_color(&color, state.color_epoch().next());
        assert_eq!(state.scene_mut().invalidations(), invalidations + 1);
        assert_eq!(old != *state.encode(), plan_changed);
        let (id, damage) = present(&mut state, &mut renderer, &SceneSnapshot::default()).unwrap();
        assert_eq!(damage, full());
        let clears: Vec<_> = renderer
            .frames()
            .last()
            .unwrap()
            .ops
            .iter()
            .flat_map(|op| match op {
                RecordedOp::Clear { at, .. } => at.as_slice(),
                _ => &[],
            })
            .map(|r| {
                Rect::from_edges(r.loc.x, r.loc.y, r.loc.x + r.size.w, r.loc.y + r.size.h).unwrap()
            })
            .collect();
        let encode =
            coverage::check(&clears, state.scene_mut().size(), SceneContents::Unknown).unwrap();
        changes.push(encode);
        for point in [older_buffer, image, latest] {
            assert_eq!(changes.since(Some(point)), EncodeDamage::Full);
        }
        release(&mut state, id);
    }
}

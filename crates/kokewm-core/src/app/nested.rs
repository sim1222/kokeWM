// SPDX-License-Identifier: GPL-3.0-or-later
//! The nested mode: the runtime composed with the nested backend and its output.
//!
//! Start-up (after the signal source, which `app::run` creates first): connect to the host,
//! open the GPU of the host's main device, create the renderer, probe which host buffer
//! formats the host accepts, create the display, open the host window, create the output,
//! then listen for clients and start the `--run` ones.
//!
//! Every host fact goes through the pure `NestedOutputDriver`, whose pacing decisions this
//! module carries out: frame callbacks for clients, commits without a buffer, the pacing
//! timer, and one render per decision at the end of a loop iteration. Client commits
//! (including those a fence wait applies later) reach the driver through the state's
//! redraw requests, taken after every iteration.
//!
//! The host seat's input arrives as `InputEvent`s in the backend's queue, drained after
//! the host facts and handed to `app::input`; positions are in the output's logical space,
//! which the backend learns from here (`set_pointer_space`). Bindings are written with the
//! configuration's Mod key, under `mod = "auto"` the host's (Super where it lets kokeWM
//! inhibit its shortcuts). What the input asks of
//! the backend is carried out right after (`app::actions`), and a timer wakes the loop for
//! the repeat of a held binding. Another wakes it for the policy's deadlines (`app::policy`).

mod host_commits;
mod host_format;
mod ipc;
pub(crate) mod scale;

#[cfg(all(test, feature = "gpu-tests"))]
mod gpu_tests;

use std::fs::File;
use std::io::Write as _;
use std::time::Duration;

use calloop::{EventLoop, LoopHandle, LoopSignal};
use koke_geom::{OutputFrame, Point, Transform};
use koke_gpu::{DrmNodeId, GpuDevice, GpuError};
use koke_resource::census::Census;
use koke_resource::retire::GpuPoint;
use koke_time::MonoTime;
use koke_timing::{BufferlessCommit, ClockActions};
use smithay::backend::allocator::dmabuf::DmabufAllocator;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
use smithay::backend::drm::DrmNode;
use smithay::backend::renderer::utils::Buffer;
use smithay::output::{Output, PhysicalProperties, Subpixel};
use smithay::reexports::wayland_server::Display;

use super::State;
use super::actions::{self, Launcher};
use super::cli::{BackendConfig, LaunchConfig, ValidationMode};
use super::clock_log;
use super::control::{BackendControl, ConfigureMode, ControlError};
use super::deadline::DeadlineTimer;
use super::debug_scene::{DebugScene, PatternColor};
use super::deferred::AppData;
use super::effects::session_trials;
use super::entry::{LaunchError, LaunchErrorKind};
use super::env_import::SessionKind;
use super::frame_counts::{Attempt, FrameCounts, IterationAsks};
use super::frame_times::RecentFrames;
use super::input;
use super::power::PowerAnswer;
use super::presentation::{Redraw, Shown};
use super::rebuild_host::OutputsRebuild;
use super::recovery::{LostCause, Recovery, RecoveryStep, RenderDeviceFactory};
use super::redraw::{DamageCause, DamageCauses};
use super::render_device::VkRenderDeviceFactory;
use super::runtime::Runtime;
use super::selfcheck::ExitStatus;
use super::stats::{FrameLog, FrameReport, FramesInFlight, StatsOutcome, StatsWriter};
use super::stop::{SessionSignals, SessionStop, Stop};
use super::supervisor::ServiceId;
use crate::backend::nested::driver::{NestedOutputDriver, PresentResultKind};
use crate::backend::nested::formats::host_candidates;
use crate::backend::nested::geometry::HostGeometry;
use crate::backend::nested::host::{
    HostConnection, HostState, LatestCommit, WaylandHostWindow, insert_host_source,
};
use crate::backend::nested::host_input::PointerSpace;
use crate::backend::nested::{HostError, HostEvent, HostPresentation, NestedWindowConfig};
use crate::config::ModContext;
use crate::input::OutputId;
use crate::output::configure::{DesiredColor, HeadId, KmsStep, Power};
use crate::output::nested::NestedPresenter;
use crate::output::render_state::{FrameError, FrameOutcome, RENDER_FAILED};
use crate::output::{OutputRenderState, PresentError};
use crate::vk_smithay::{OutputScene, VkRenderer};
use host_commits::HostCommitFrames;
use host_format::{HostBufferFormat, PREFERRED, host_buffer_format};
use scale::{NestedOutputState, NestedScalePolicy};

/// The title of the host window.
const WINDOW_TITLE: &str = "kokeWM nested";
/// The app_id of the host window.
const WINDOW_APP_ID: &str = "kokewm-nested";
/// The name of kokeWM's output.
const OUTPUT_NAME: &str = "nested-1";
/// The one head of the nested mode: the host window.
const NESTED_HEAD: HeadId = HeadId(0);
/// Presents that may fail in a row before the session ends (PresentFailed).
const MAX_CONSECUTIVE_FAILURES: u32 = 8;
/// Renders at the end of one loop iteration, at most (a render's result may ask for one
/// more, e.g. after a failure that already expired).
const MAX_RENDERS_PER_ITERATION: usize = 2;

/// The allocator of host buffers: GBM on the render node, as for scanout on the TTY.
pub(crate) type HostAllocator = DmabufAllocator<GbmAllocator<File>>;

/// The output of the nested mode.
pub(crate) type NestedOutput =
    OutputRenderState<OutputScene, NestedPresenter<WaylandHostWindow, HostAllocator>>;

/// The loop data of the nested mode.
pub(crate) struct NestedApp {
    runtime: Runtime,
    host: HostState,
    driver: NestedOutputDriver,
    /// `None` only while exiting.
    output: Option<NestedOutput>,
    /// The output's id in the state's outputs.
    output_id: OutputId,
    output_state: NestedOutputState,
    scale_policy: NestedScalePolicy,
    handle: LoopHandle<'static, NestedApp>,
    /// The latest pacing decision asks for a render, of a frame expected to be seen then
    /// (ADR-006; nothing reads the target yet).
    render_target: Option<MonoTime>,
    /// The pacing timer.
    pacing: DeadlineTimer<NestedApp>,
    stats: Option<FrameLog>,
    /// The frames the GPU may still render, for the stats.
    frames_in_flight: FramesInFlight,
    /// The latest frames and their GPU pass times (`kokectl debug frames`, m3-plan Z3).
    recent: RecentFrames,
    /// What the iterations asked of the output and what its attempts ended in
    /// (`kokectl debug frames`; `app::frame_counts`).
    counts: FrameCounts,
    /// The number of the host window's latest commit, for the stats and the presentation
    /// feedback.
    host_commit: LatestCommit,
    /// The host tells when kokeWM's commits show (`HostCaps::presentation`); otherwise the
    /// clients' content shows, for their presentation feedback, when committed to it.
    host_presents: bool,
    /// The frames committed to a host that tells when they show, by their host commits,
    /// until it tells.
    awaiting_host: HostCommitFrames,
    /// What the `--debug-*` flags draw, and when it started.
    debug: DebugScene,
    debug_start: MonoTime,
    /// Wakes the loop while the debug scene moves.
    animation_timer: DeadlineTimer<NestedApp>,
    stop: SessionStop,
    /// The device-loss recovery (ADR-021, m3-plan Z2).
    recovery: Recovery,
    /// Opens the renderer of the next generation after a device loss.
    devices: Box<dyn RenderDeviceFactory<Renderer = VkRenderer>>,
    /// Gives up a rebuild that flips no frame of the new device in time.
    recovery_timer: DeadlineTimer<NestedApp>,
    /// `--debug-allow-gpu-lost`: whether `kokectl debug gpu-lost` may inject a loss.
    debug_allow_gpu_lost: bool,
    /// Wakes the loop at once when the end of an iteration left redraw requests.
    wake: LoopSignal,
    /// Wakes the loop for the input's next deadline (a held binding's repeat).
    input_timer: DeadlineTimer<NestedApp>,
    /// Wakes the loop when a batch of window operations stops waiting for sizes.
    txn_timer: DeadlineTimer<NestedApp>,
    /// Wakes the loop for the fallback's frame callbacks (what the output does not pace).
    frame_callbacks_timer: DeadlineTimer<NestedApp>,
    /// Wakes the loop when an idle notification is due (`after_iteration` sends it).
    idle_timer: DeadlineTimer<NestedApp>,
    /// Wakes the loop for the policy (an answer's deadline, a ping).
    policy_timer: DeadlineTimer<NestedApp>,
    /// Wakes the loop at the capture engine's deadline (a screen cast's frame).
    capture_timer: DeadlineTimer<NestedApp>,
}

impl NestedApp {
    /// Starts the nested mode on `host` up to its output (start-up steps 2 to 7, and the
    /// host, display and maintenance sources of step 9).
    pub(crate) fn start(
        cfg: &LaunchConfig,
        mut host: HostConnection,
        handle: LoopHandle<'static, NestedApp>,
        signal: LoopSignal,
    ) -> Result<Self, LaunchError> {
        let BackendConfig::Nested {
            size,
            scale: scale_policy,
        } = cfg.backend
        else {
            unreachable!("app::run starts the nested mode for --backend nested only");
        };
        let census = Census::default();

        let mut devices = VkRenderDeviceFactory::new(
            DrmNodeId::from_dev(host.caps().formats.main_device()),
            &census,
            cfg,
        );
        let mut vk = devices.open_first()?;

        let mut alloc = host_allocator(vk.gpu())?;
        let candidates = host_candidates(
            host.caps().formats.formats(),
            &vk.render_formats(),
            &PREFERRED,
        );
        host.probe_imports(&mut alloc, &candidates)
            .map_err(LaunchErrorKind::Host)?;
        let format = host_buffer_format(&host.caps().accepted, &vk.render_formats(), |f, m| {
            vk.max_target_edge(f, m)
        })
        .map_err(LaunchErrorKind::Host)?;
        tracing::info!(
            fourcc = %format.fourcc,
            modifiers = ?format.modifiers,
            max_edge = format.max_edge,
            "host buffer format"
        );

        let display =
            Display::<State>::new().map_err(|e| LaunchErrorKind::Io(std::io::Error::other(e)))?;
        let dh = display.handle();
        let mut state = State::new(&dh, census.clone());
        state
            .advertise_dmabuf(vk.main_device(), &vk.dmabuf_formats())
            .map_err(LaunchErrorKind::Io)?;
        state.offer_explicit_sync_on(vk.gpu().info().render_node);

        let window_cfg = NestedWindowConfig {
            title: WINDOW_TITLE.into(),
            app_id: WINDOW_APP_ID.into(),
            initial: size,
            request_ssd: true,
        };
        tracing::info!(mod_key = ?host.caps().mod_key, "the Mod key of the nested mode");
        let mods = ModContext::Nested {
            host_mod: host.caps().mod_key,
        };
        let window = host
            .open_window(&window_cfg)
            .map_err(LaunchErrorKind::Host)?;
        let host_commit = window.latest_commit();
        let host_presents = host.caps().presentation;

        let driver = NestedOutputDriver::new(&window_cfg, format.max_edge);
        let output_state = NestedOutputState::from_host(driver.geometry(), scale_policy);
        let output = Output::new(
            OUTPUT_NAME.into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "kokeWM".into(),
                model: "nested".into(),
                serial_number: String::new(),
            },
        );
        output.create_global::<State>(&dh);
        let scene = vk
            .create_output_scene(output_state.mode_px)
            .map_err(LaunchErrorKind::Renderer)?;
        let HostBufferFormat {
            fourcc, modifiers, ..
        } = format;
        let frame = output_frame(&output_state);
        let render_state = OutputRenderState::new(output, frame, scene, |output| {
            NestedPresenter::new(window, alloc, (fourcc, modifiers), output, census.clone())
        });
        let output_id = state.add_output(render_state.output().clone(), frame, NESTED_HEAD);
        let mut runtime = Runtime::new(display, state, vk, census);
        if !host_presents {
            runtime.state_mut().agent_no_presentation();
        }
        runtime.state_mut().set_font_dir(cfg.font_dir.clone());
        runtime.start_config(&handle, |app| &mut app.runtime, &cfg.dirs, mods)?;
        runtime.state_mut().start_effects(session_trials(cfg));
        runtime.state_mut().place_shader_pipelines(cfg);
        // The default package draws kokeWM's effects (E4) and its overview modes (O4): the
        // built-ins no longer stand in; with no source of effects the transitions are at once
        // (J-5683), and with no declared mode no overview mode opens (m7-plan 4.8).
        runtime
            .state_mut()
            .set_built_ins(crate::app::declared_copy::source::BuiltIns::Retired);
        // kokeWM's copy of the policy's UI (m6-plan U10; `app::ui::last_good`).
        runtime
            .state_mut()
            .start_last_good(cfg.dirs.state.as_deref());

        let (source, mut host_state) = host.into_event_source();
        host_state.set_pointer_space(PointerSpace::new(
            output_id,
            driver.geometry(),
            output_state.scale,
        ));
        insert_host_source(source, &handle, |app| &mut app.host, Self::on_host_events)
            .map_err(LaunchErrorKind::Host)?;
        runtime.insert_display_source(&handle, |app| &mut app.runtime)?;
        runtime.insert_ui_wakes(&handle)?;
        runtime.insert_screenshot_wake(&handle)?;
        runtime.insert_shader_wake(&handle)?;
        Runtime::insert_maintain_timer(&handle, |app| &mut app.runtime, Self::gpu_failed)?;
        let stats = cfg
            .stats
            .as_deref()
            .map(StatsWriter::create)
            .transpose()
            .map_err(LaunchErrorKind::Io)?
            .map(FrameLog::new);

        let now = runtime.now();
        let mut app = Self {
            runtime,
            host: host_state,
            driver,
            output: Some(render_state),
            output_id,
            output_state,
            scale_policy,
            pacing: DeadlineTimer::new(handle.clone(), Self::on_pacing_timer),
            animation_timer: DeadlineTimer::new(handle.clone(), Self::on_animation_timer),
            input_timer: DeadlineTimer::new(handle.clone(), Self::on_input_timer),
            txn_timer: DeadlineTimer::new(handle.clone(), Self::on_txn_timer),
            frame_callbacks_timer: DeadlineTimer::new(
                handle.clone(),
                Self::on_frame_callbacks_timer,
            ),
            idle_timer: DeadlineTimer::new(handle.clone(), Self::on_idle_timer),
            policy_timer: DeadlineTimer::new(handle.clone(), Self::on_policy_timer),
            capture_timer: DeadlineTimer::new(handle.clone(), Self::on_capture_timer),
            recovery_timer: DeadlineTimer::new(handle.clone(), Self::on_recovery_timer),
            handle,
            render_target: None,
            stats,
            frames_in_flight: FramesInFlight::default(),
            recent: RecentFrames::default(),
            counts: FrameCounts::default(),
            host_commit,
            host_presents,
            awaiting_host: HostCommitFrames::default(),
            debug: DebugScene::new(&cfg.debug, PatternColor::nominal()),
            debug_start: now,
            wake: signal.clone(),
            stop: SessionStop::new(cfg, signal),
            recovery: Recovery::new(cfg.recovery),
            devices: Box::new(devices),
            debug_allow_gpu_lost: cfg.debug_allow_gpu_lost,
        };
        app.arm_animation(now);
        Ok(app)
    }

    /// Handles the host events dispatched into `host` (the `after` callback of the host
    /// source); an error means the host is lost.
    pub(crate) fn on_host_events(&mut self, r: Result<(), HostError>) {
        if let Err(e) = r {
            tracing::error!(%e, "lost the host");
            self.stop.stop(Stop::HostLost);
            return;
        }
        let told: Vec<HostPresentation> = self.host.drain_presentation().collect();
        for told in told {
            self.host_presented(told);
        }
        let events: Vec<HostEvent> = self.host.drain_events().collect();
        for event in events {
            let now = self.runtime.now();
            if event == HostEvent::FrameDone {
                let runtime = &self.runtime;
                self.recent.settle(|point| runtime.frame_times(point));
                if let Some(stats) = &mut self.stats {
                    stats.gpu_times(|point| runtime.frame_times(point));
                    stats.frame_done(now, self.driver.has_work());
                }
                let settled = self.recent.take_settled();
                self.runtime
                    .state_mut()
                    .effects_frames_settled(self.output_id, &settled);
            }
            let update = self.driver.on_host_event(event, now);
            if let Some(geometry) = update.geometry {
                self.follow_host(&geometry);
            }
            if let Some(id) = update.released
                && let Some(output) = &mut self.output
            {
                output.presenter_mut().released(id);
            }
            if update.close {
                tracing::info!("the host closed the window");
                self.stop.stop(Stop::Requested);
            }
            self.apply(update.pacing);
        }
        self.on_host_input();
    }

    /// The host told of commit `told`'s showing: the feedback of its frame alone is presented
    /// with what the host told (and the pacing told when it was seen), or discarded. The
    /// other frames stay: the host may tell of its commits out of order.
    fn host_presented(&mut self, told: HostPresentation) {
        match told {
            HostPresentation::Presented {
                commit,
                time,
                refresh,
                seq,
                flags,
            } => {
                let at = MonoTime::from_since_origin(time);
                if let Some(frame) = self.awaiting_host.told(commit) {
                    let shown = Shown::relayed(at, refresh, seq, flags);
                    self.runtime
                        .state_mut()
                        .frame_shown_one(self.output_id, frame, shown);
                }
                let decision = self
                    .driver
                    .on_host_presented(at, refresh, self.runtime.now());
                self.apply(decision);
            }
            HostPresentation::Discarded { commit } => {
                if let Some(frame) = self.awaiting_host.told(commit) {
                    self.runtime
                        .state_mut()
                        .frame_discarded_one(self.output_id, frame);
                }
            }
        }
    }

    /// Hands the host seat's input to the app.
    fn on_host_input(&mut self) {
        let events: Vec<_> = self.host.drain_input().collect();
        if events.is_empty() {
            return;
        }
        for event in events {
            input::handle(self.runtime.state_mut(), event);
        }
        self.after_input();
    }

    /// The input timer fired: a held binding may repeat.
    fn on_input_timer(&mut self) {
        self.input_timer.fired();
        let now = self.runtime.now();
        input::repeat(self.runtime.state_mut(), now);
        self.after_input();
    }

    /// Carries out what the input asked of the backend, and arms the input timer.
    fn after_input(&mut self) {
        self.carry_out_actions();
        let now = self.runtime.now();
        let deadline = self.runtime.state().input_deadline();
        if let Err(e) = self.input_timer.set(deadline, now) {
            tracing::error!(error = %e, "cannot arm the input timer");
            self.stop
                .stop(Stop::Fatal(LaunchErrorKind::EventLoop(e).into()));
        }
    }

    /// Carries out what the input and the policy asked of the backend (`app::actions`).
    fn carry_out_actions(&mut self) {
        for action in self.runtime.state_mut().take_actions() {
            actions::carry_out(action, self);
        }
    }

    /// A batch of window operations waited for its windows' sizes long enough: it applies
    /// (`after_iteration` draws it and arms the timer again).
    fn on_txn_timer(&mut self) {
        self.txn_timer.fired();
        let now = self.runtime.now();
        self.runtime.state_mut().apply_due_batches(now);
    }

    /// The capture engine's deadline came (`after_iteration` arms the timer again).
    fn on_capture_timer(&mut self) {
        self.capture_timer.fired();
        self.runtime.state_mut().capture_deadline_passed();
    }

    /// The fallback's frame callbacks are due (`after_iteration` arms the timer again).
    fn on_frame_callbacks_timer(&mut self) {
        self.frame_callbacks_timer.fired();
        let now = self.runtime.now();
        self.runtime.state_mut().frame_callbacks_due(now);
    }

    /// An idle notification is due: `after_iteration` sends it and arms the timer again.
    fn on_idle_timer(&mut self) {
        self.idle_timer.fired();
    }

    /// The policy's deadline came: what is due applies, and the input it held goes on.
    fn on_policy_timer(&mut self) {
        self.policy_timer.fired();
        self.runtime.state_mut().policy_due();
        self.after_input();
    }

    /// The pacing timer fired.
    fn on_pacing_timer(&mut self) {
        self.pacing.fired();
        let now = self.runtime.now();
        let decision = self.driver.on_timer(now);
        self.apply(decision);
    }

    /// The debug scene's timer fired: the loop iteration it ends with draws the scene again
    /// (`after_iteration`), and the timer is armed for the next tick.
    fn on_animation_timer(&mut self) {
        self.animation_timer.fired();
        let now = self.runtime.now();
        self.arm_animation(now);
    }

    /// Arms the debug scene's timer a tick after `now` while the scene moves and the
    /// session is not stopping.
    fn arm_animation(&mut self, now: MonoTime) {
        let tick = (self.debug.is_animated() && !self.stop.is_stopping())
            .then(|| now.checked_add(DebugScene::TICK))
            .flatten();
        if let Err(e) = self.animation_timer.set(tick, now) {
            tracing::error!(error = %e, "cannot arm the debug scene's timer");
            self.stop
                .stop(Stop::Fatal(LaunchErrorKind::EventLoop(e).into()));
        }
    }

    /// The GPU failed (from the idle maintenance or a completion).
    fn gpu_failed(&mut self, e: GpuError) {
        if matches!(e, GpuError::DeviceLost) {
            self.on_device_lost(LostCause::Detected);
        } else {
            tracing::error!(%e, "the GPU failed");
        }
    }

    /// A device loss: the recovery records it, and the loop's next iteration rebuilds the
    /// device ([`rebuild_after_loss`](Self::rebuild_after_loss)); nothing renders until
    /// then. A loss too many ends the session (exit code 1).
    fn on_device_lost(&mut self, cause: LostCause) {
        if self.stop.is_stopping() {
            return;
        }
        self.runtime.state_mut().effects_device_lost();
        let now = self.runtime.now();
        match self.recovery.lost(cause, now) {
            RecoveryStep::Rebuild => self.wake.wakeup(),
            RecoveryStep::GiveUp => self
                .stop
                .stop(Stop::Fatal(LaunchErrorKind::DeviceLost.into())),
        }
    }

    /// Rebuilds the device a loss left pending, with a new scene for the output (ADR-021),
    /// at the top of an iteration, where no render is in progress. Returns whether the
    /// output is to be drawn again. A rebuild that fails ends the session (exit code 1).
    fn rebuild_after_loss(&mut self) -> bool {
        if !self.recovery.blocks_rendering() || self.stop.is_stopping() {
            return false;
        }
        let id = self.output_id;
        let outputs = self.output.iter_mut().map(|output| (id, output));
        let mut host = OutputsRebuild::new(&mut self.runtime, &self.handle, outputs);
        let rebuilt = self.recovery.run_pending(&mut host, &mut *self.devices);
        let redraw = host.redraw_asked();
        if rebuilt.is_err() {
            self.stop
                .stop(Stop::Fatal(LaunchErrorKind::DeviceLost.into()));
            return false;
        }
        // The watchdog counts from the rebuild's end, and so does its timer.
        let now = self.runtime.now();
        self.arm_recovery_timer(now);
        redraw
    }

    /// The watchdog of a rebuild: it gives up (exit code 1) once no frame of the new device
    /// reached the host in time.
    fn on_recovery_timer(&mut self) {
        self.recovery_timer.fired();
        let now = self.runtime.now();
        if self.recovery.tick(now) == Some(RecoveryStep::GiveUp) {
            self.stop
                .stop(Stop::Fatal(LaunchErrorKind::DeviceLost.into()));
            return;
        }
        self.arm_recovery_timer(now);
    }

    /// Arms the watchdog's timer at the recovery's deadline, or disarms it.
    fn arm_recovery_timer(&mut self, now: MonoTime) {
        if let Err(e) = self.recovery_timer.set(self.recovery.deadline(), now) {
            tracing::error!(error = %e, "cannot arm the recovery's timer");
            self.stop
                .stop(Stop::Fatal(LaunchErrorKind::EventLoop(e).into()));
        }
    }

    /// The end of every loop iteration: deferred requests, what the iteration asked of the
    /// backend, the redraw requests of the iteration's commits, the render the pacing asks
    /// for, then the flush.
    fn after_iteration(&mut self) {
        let rebuilt = self.rebuild_after_loss();
        if let Some(stats) = &mut self.stats {
            stats.woke();
        }
        if let Err(e) = self
            .runtime
            .process_deferred(&self.handle, |app| &mut app.runtime)
        {
            self.gpu_failed(e);
        }
        self.carry_out_actions();
        // The decorations' loop: their configures, layouts, publications and notices
        // (`app::ui::drive`), before the deadlines and the frames.
        self.runtime.state_mut().run_decorations();
        let now = self.runtime.now();
        let deadline = self.runtime.state().txn_deadline();
        if let Err(e) = self.txn_timer.set(deadline, now) {
            tracing::error!(error = %e, "cannot arm the window batches' timer");
            self.stop
                .stop(Stop::Fatal(LaunchErrorKind::EventLoop(e).into()));
        }
        let idle = self.runtime.state_mut().follow_idle(now);
        if let Err(e) = self.idle_timer.set(idle, now) {
            tracing::error!(error = %e, "cannot arm the idle timer");
            self.stop
                .stop(Stop::Fatal(LaunchErrorKind::EventLoop(e).into()));
        }
        // Output-management clients are told the outputs as heads; their configurations fail
        // (this backend changes no output while running).
        crate::app::shell::heads::served::serve(self);
        // The host's window has no power to set (DPMS is the TTY's): the
        // output-power controls that asked are told it cannot.
        for (head, ask) in self.runtime.state_mut().take_power_requests() {
            if let Err(e) = self.set_power(head, ask.power()) {
                tracing::debug!(%e, ?ask, "the output's power is not set");
                self.runtime
                    .state_mut()
                    .power_answered(head, PowerAnswer::Unsupported);
            }
        }
        // No flip of these outputs outlives a sleep: a sleep waiting for them may come.
        self.runtime.settle_sleep(true);
        let deadline = self.runtime.state().policy_deadline();
        if let Err(e) = self.policy_timer.set(deadline, now) {
            tracing::error!(error = %e, "cannot arm the policy's timer");
            self.stop
                .stop(Stop::Fatal(LaunchErrorKind::EventLoop(e).into()));
        }
        let redraw = self.runtime.state_mut().take_redraw();
        // The output counts the iteration with what its requests ask of it, as they are
        // handed out (`app::frame_counts`): an animation is no damage there.
        let own = DamageCauses::default()
            .with(DamageCause::Rebuilt, rebuilt)
            .with(DamageCause::DebugScene, self.debug.is_animated());
        self.counts
            .asked(IterationAsks::of(&redraw, own, self.output_id));
        // A debug scene that moves is new at every iteration (each frame done wakes one), and
        // so is a frame after one that drew an animation in motion (ADR-027 decision 7).
        if redraw.damage_of(self.output_id).is_some()
            || rebuilt
            || self.debug.is_animated()
            || redraw.animating.contains(&self.output_id)
        {
            let decision = self.driver.on_damage(now);
            self.apply(decision);
        }
        if redraw.frame_callbacks.contains(&self.output_id) {
            let decision = self.driver.on_client_frame_request(now);
            self.apply(decision);
        }
        for _ in 0..MAX_RENDERS_PER_ITERATION {
            if self.render_target.is_none() || self.stop.is_stopping() {
                break;
            }
            self.render();
        }
        // The captures drawn on offscreens of their own (ADR-010 decision 5).
        if !self.stop.is_stopping() && !self.recovery.blocks_rendering() {
            for (point, buffers) in self.runtime.draw_offscreen_captures() {
                self.hold_until(point, buffers);
            }
        }
        // The client buffers of the offscreen draws (layers, snapshots) that the
        // iteration's submissions recorded, held as a frame's (ADR-003's M4 addendum, 5).
        for (point, buffers) in self.runtime.take_offscreen_inputs() {
            self.hold_until(point, buffers);
        }
        // After the pacing, whose frame callbacks may hand surfaces to the fallback.
        let deadline = self.runtime.state().frame_callbacks_deadline();
        if let Err(e) = self.frame_callbacks_timer.set(deadline, self.runtime.now()) {
            tracing::error!(error = %e, "cannot arm the frame callbacks' timer");
            self.stop
                .stop(Stop::Fatal(LaunchErrorKind::EventLoop(e).into()));
        }
        // Commits a frame let go after the requests were taken (`app::frame_callbacks`).
        if self.runtime.state().redraw_pending() {
            self.wake.wakeup();
        }
        self.stop
            .after_iteration(|| self.runtime.clients_are_gone());
        self.runtime.flush_clients();
        // A capture that ended in the flush (its source went) takes the capture indicator's
        // badge away in another iteration (`app::capture::indicator`).
        if self.runtime.state().capture_indicator_behind() {
            self.wake.wakeup();
        }
        // A window shot left for the next loop (one is drawn a loop), or one read back whose
        // offscreen images the pool takes back, wakes another iteration, while the offscreen
        // captures are drawn at all (`app::screenshot`'s `window`).
        if !self.stop.is_stopping()
            && !self.recovery.blocks_rendering()
            && self.runtime.state().window_shots_behind()
        {
            self.wake.wakeup();
        }
        // A shared window's Captured look that turned in the flush is laid out in another
        // iteration (`app::ui::drive`).
        if self.runtime.state().decorations_behind() {
            self.wake.wakeup();
        }
        // The IPC subscribers hear what the iteration changed (`app::ipc`).
        crate::app::ipc::publish_events(self);
        // After the flush, where the captures took their frames.
        let deadline = self.runtime.state().capture_deadline();
        if let Err(e) = self.capture_timer.set(deadline, self.runtime.now()) {
            tracing::error!(error = %e, "cannot arm the capture's timer");
            self.stop
                .stop(Stop::Fatal(LaunchErrorKind::EventLoop(e).into()));
        }
    }

    /// Carries out a pacing decision: its diagnostics, frame callbacks, a commit without a
    /// buffer, the render wish and the timer. Nothing is paced once the session is stopping.
    ///
    /// Each frame done of the host answers the surfaces the output paces (at the host's
    /// rate, which kokeWM does not know, so none waits for a later one); were some left
    /// waiting, the clock would be asked again, and its answer to that is never at once.
    fn apply(&mut self, d: ClockActions) {
        clock_log::write(&d.diagnostics);
        if self.stop.is_stopping() {
            return;
        }
        let now = self.runtime.now();
        let waiting = d.send_client_frames
            && self
                .runtime
                .state_mut()
                .send_frame_callbacks(self.output_id, now, None);
        match d.bufferless_commit {
            BufferlessCommit::None => {}
            BufferlessCommit::FrameOnly => self.commit_without_buffer(None, now),
            BufferlessCommit::Ack(serial) => self.commit_without_buffer(Some(serial), now),
        }
        self.render_target = d.render;
        if let Err(e) = self.pacing.set(d.timer, now) {
            tracing::error!(error = %e, "cannot arm the pacing timer");
            self.stop
                .stop(Stop::Fatal(LaunchErrorKind::EventLoop(e).into()));
        }
        if waiting {
            let decision = self.driver.on_client_frame_request(now);
            self.apply(decision);
        }
    }

    fn commit_without_buffer(&mut self, ack: Option<u32>, now: MonoTime) {
        let Some(output) = &mut self.output else {
            return;
        };
        match output.presenter_mut().commit_without_buffer(ack) {
            Ok(()) => {
                self.driver.bufferless_committed(ack);
                if let Some(stats) = &mut self.stats {
                    let report = FrameReport {
                        outcome: StatsOutcome::Bufferless,
                        t_render: now,
                        t_commit: Some(now),
                        ack,
                        in_flight: None,
                        in_fence: None,
                        modeset: false,
                        frame: None,
                        point: None,
                        t_damage: None,
                    };
                    stats.nested_frame(report, Some(self.host_commit.get()));
                }
            }
            Err(e) => {
                tracing::error!(%e, "a commit without a buffer failed");
                self.stop.stop(Stop::HostLost);
            }
        }
    }

    /// Presents one frame and hands its result to the driver.
    fn render(&mut self) {
        if self.recovery.blocks_rendering() {
            return;
        }
        let target = self
            .render_target
            .take()
            .unwrap_or_else(|| self.runtime.now());
        let Some(output) = &mut self.output else {
            return;
        };
        let plan = self.driver.commit_plan();
        let mut snapshot = self.runtime.scene_at(self.output_id, target, &*output);
        let locked = snapshot.lock.is_some();
        let t_render = self.runtime.now();
        if let Some(frame) = self.runtime.state().output_frame(self.output_id) {
            let t = t_render.saturating_duration_since(self.debug_start);
            self.debug.add_to(&mut snapshot, &frame, t);
        }
        let result = output.present(self.runtime.renderer_mut(), &snapshot, plan.clone());
        self.counts.attempted(Attempt::of(&result));
        self.runtime.state_mut().aero_frame_done(
            self.output_id,
            output.scene_mut(),
            result.as_ref().err(),
        );
        let now = self.runtime.now();
        let mut in_flight = None;
        let mut submitted = None;
        // A fifo barrier the redraw latched clears at the output's next frame.
        let mut latched = false;
        let (kind, outcome) = match result {
            Ok(FrameOutcome::Queued {
                frame,
                client_buffers,
                captures,
                planes: _,
                user_drawn,
            }) => {
                if let Some(point) = frame.gpu_work {
                    in_flight = self.count_in_flight(point);
                    self.runtime
                        .state_mut()
                        .effects_submitted(self.output_id, point, &user_drawn);
                    self.hold_until(point, client_buffers);
                }
                submitted = Some(frame);
                self.recent.queued(frame, t_render, None);
                // Captures drawn without the frame complete on the GPU's timeline too.
                if let Some(point) = captures {
                    self.hold_until(point, Vec::new());
                    self.recent.captured(point, t_render);
                }
                self.stop.frame_submitted();
                // The host took a frame of the new device: the rebuild's watchdog stops.
                if self.recovery.deadline().is_some() {
                    self.recovery.flipped(self.output_id, frame);
                    self.arm_recovery_timer(now);
                }
                let state = self.runtime.state_mut();
                latched = state.output_redrawn(self.output_id, Redraw::Submitted(frame.id));
                if self.host_presents {
                    let commit = self.host_commit.get();
                    if let Some(forgotten) = self.awaiting_host.committed(commit, frame.id) {
                        state.frame_discarded_one(self.output_id, forgotten);
                    }
                } else {
                    // A commit alone cannot confirm that a consent prompt was visible.
                    state.agent_display_failed();
                    state.frame_shown(self.output_id, frame.id, Shown::committed(now));
                }
                (PresentResultKind::Committed, StatsOutcome::Submitted)
            }
            Ok(outcome @ (FrameOutcome::Skipped | FrameOutcome::Captured { .. })) => {
                // Captures drawn without a frame complete on the GPU's timeline too, and
                // `debug frames` shows their GPU time.
                if let FrameOutcome::Captured { point } = outcome {
                    self.hold_until(point, Vec::new());
                    self.recent.captured(point, t_render);
                    // They recorded the snapshot copies queued before them.
                    self.runtime
                        .state_mut()
                        .effects_snapshots_recorded(point, Some(self.output_id));
                }
                // Imports during the attempt may have staged uploads that no frame submits.
                self.runtime.flush_uploads();
                latched = self
                    .runtime
                    .state_mut()
                    .output_redrawn(self.output_id, Redraw::Unchanged);
                (PresentResultKind::Skipped, StatsOutcome::Skipped)
            }
            Err(e) => match self.present_failed(e) {
                Some(kind) => (kind, StatsOutcome::Exhausted),
                None => return,
            },
        };
        if let Some(stats) = &mut self.stats
            && kind != PresentResultKind::Failed
        {
            let committed = kind == PresentResultKind::Committed;
            let report = FrameReport {
                outcome,
                t_render,
                t_commit: committed.then_some(now),
                ack: plan.ack.filter(|_| committed),
                in_flight,
                in_fence: None,
                modeset: false,
                frame: submitted.map(|frame| frame.id),
                point: submitted.and_then(|frame| frame.gpu_work),
                t_damage: None,
            };
            stats.nested_frame(report, committed.then(|| self.host_commit.get()));
        }
        // The host shows what was committed (or skipped as unchanged).
        if locked
            && matches!(
                kind,
                PresentResultKind::Committed | PresentResultKind::Skipped
            )
        {
            self.runtime.state_mut().lock_frame_shown(self.output_id);
        }
        let decision = self.driver.after_present(kind, &plan, now);
        if kind == PresentResultKind::Failed
            && self.driver.consecutive_failures() > MAX_CONSECUTIVE_FAILURES
        {
            tracing::error!(
                failures = self.driver.consecutive_failures(),
                "presenting keeps failing"
            );
            self.stop.stop(Stop::PresentFailed);
        }
        self.apply(decision);
        if latched {
            let decision = self.driver.on_client_frame_request(now);
            self.apply(decision);
        }
    }

    /// For the stats: the frames in flight once a frame is submitted as `point`.
    fn count_in_flight(&mut self, point: GpuPoint) -> Option<u32> {
        self.stats.as_ref()?;
        let completed = self.runtime.completed().ok()?;
        Some(self.frames_in_flight.submitted(point, completed))
    }

    /// Keeps a frame's client buffers until the GPU completes `point`.
    fn hold_until(&mut self, point: GpuPoint, buffers: Vec<Buffer>) {
        let held = self.runtime.hold_until(
            point,
            buffers,
            &self.handle,
            |app| &mut app.runtime,
            Self::gpu_failed,
        );
        if let Err(e) = held {
            self.gpu_failed(e);
        }
    }

    /// What a failed present means for the driver; `None` if the session ends. The frame's
    /// client buffers stay alive until the GPU is done when it may have been submitted
    /// (CT-6).
    fn present_failed(&mut self, e: FrameError) -> Option<PresentResultKind> {
        if let Some(point) = e.hold_point(self.runtime.last_submitted()) {
            self.hold_until(point, e.client_buffers);
            if self.stop.is_stopping() {
                return None;
            }
        }
        match e.error {
            PresentError::SwapchainExhausted => Some(PresentResultKind::Exhausted),
            PresentError::Host(error) | PresentError::Undelivered { error, .. } => {
                tracing::error!(%error, "the host refused a frame");
                self.stop.stop(Stop::HostLost);
                None
            }
            error @ (PresentError::Render(_)
            | PresentError::Allocate(_)
            | PresentError::NonExportableRenderFence
            | PresentError::Kms(_)) => {
                if matches!(error, PresentError::Render(_)) {
                    tracing::warn!(error = %error.with_causes(), "{RENDER_FAILED}");
                }
                tracing::warn!(%error, "presenting a frame failed; retrying");
                if let Err(e) = self.runtime.retire() {
                    self.gpu_failed(e);
                    if self.stop.is_stopping() {
                        return None;
                    }
                }
                Some(PresentResultKind::Failed)
            }
        }
    }

    /// Follows a new host geometry: the output's new frame (mode and scale) for the render
    /// state and the windows, a new scene, and a full next frame whatever changed (C2).
    fn follow_host(&mut self, geometry: &HostGeometry) {
        let next = NestedOutputState::from_host(geometry, self.scale_policy);
        let reason = next.invalidation(&self.output_state);
        self.output_state = next;
        self.host
            .set_pointer_space(PointerSpace::new(self.output_id, geometry, next.scale));
        let Some(output) = &mut self.output else {
            return;
        };
        let frame = output_frame(&next);
        match self
            .runtime
            .renderer_mut()
            .create_output_scene(next.mode_px)
        {
            Ok(scene) => output.reconfigure(frame, scene, reason),
            Err(e) => {
                tracing::error!(%e, "cannot create the output scene");
                self.stop
                    .stop(Stop::Fatal(LaunchErrorKind::Renderer(e).into()));
                return;
            }
        }
        self.runtime
            .state_mut()
            .output_changed(self.output_id, frame);
    }

    /// Serves until the loop stops: announces the socket, starts the `--run` clients and
    /// the services, and runs the loop.
    fn serve(
        &mut self,
        event_loop: &mut EventLoop<'static, NestedApp>,
        run: &[String],
        socket: &str,
    ) -> Result<(), LaunchError> {
        let mut stdout = std::io::stdout();
        writeln!(stdout, "KOKEWM_READY socket={socket}")
            .and_then(|()| stdout.flush())
            .map_err(LaunchErrorKind::Io)?;
        self.runtime.spawn_clients(run, socket)?;
        let handle = self.handle.clone();
        let startup = self.runtime.state().startup_entries();
        self.runtime.start_services(
            &handle,
            |app| &mut app.runtime,
            &startup,
            socket,
            SessionKind::Nested,
        );
        event_loop
            .run(None, self, NestedApp::after_iteration)
            .map_err(LaunchErrorKind::EventLoop)?;
        Ok(())
    }

    /// Ends the session, however it stopped, through [`Runtime::exit`] (with one more
    /// dispatch of `event_loop`, and the output dropped with the rest of the app), and
    /// reports the exit checks. A fatal error is returned once all that is done.
    fn exit(
        mut self,
        event_loop: &mut EventLoop<'static, NestedApp>,
        census_check: bool,
        validation: ValidationMode,
    ) -> Result<ExitStatus, LaunchError> {
        if let Some(stats) = &mut self.stats {
            stats.flush();
        }
        if self.stop.is_orderly() {
            self.runtime.stops_in_order();
        }
        let handle = self.handle.clone();
        let mut stop = None;
        let checks = Runtime::exit(
            self,
            |app| &mut app.runtime,
            &handle,
            |app| {
                if let Err(e) = event_loop.dispatch(Some(Duration::ZERO), app) {
                    tracing::warn!(%e, "the dispatch after closing the clients failed");
                }
            },
            |app| {
                stop = app.stop.into_reason();
                app.runtime
            },
        );
        SessionStop::conclude(stop, &checks, census_check, validation)
    }
}

impl AppData for NestedApp {
    fn state_mut(&mut self) -> &mut State {
        self.runtime.state_mut()
    }
}

/// The nested backend has no VT, and its one output is as the host window is: it only
/// exits.
impl BackendControl for NestedApp {
    fn switch_vt(&mut self, _vt: u32) -> Result<(), ControlError> {
        Err(ControlError::Unsupported)
    }

    fn configure_outputs(
        &mut self,
        _mode: ConfigureMode,
        _kms: &[KmsStep],
    ) -> Result<(), ControlError> {
        Err(ControlError::Unsupported)
    }

    fn set_power(&mut self, _head: HeadId, _power: Power) -> Result<(), ControlError> {
        Err(ControlError::Unsupported)
    }

    fn set_color(&mut self, _head: HeadId, _color: DesiredColor) -> Result<(), ControlError> {
        Err(ControlError::Unsupported)
    }

    fn request_exit(&mut self) {
        self.stop.stop(Stop::Requested);
    }
}

impl Launcher for NestedApp {
    fn start_program(&mut self, argv: &[String]) {
        let handle = self.handle.clone();
        self.runtime
            .start_program(&handle, |app| &mut app.runtime, argv);
    }

    fn restart_service(&mut self, svc: ServiceId) {
        let handle = self.handle.clone();
        let restarted = self
            .runtime
            .restart_service(&handle, |app| &mut app.runtime, svc);
        if let Err(e) = restarted {
            tracing::warn!(service = ?svc, %e, "cannot restart a service");
        }
    }
}

/// The frame of kokeWM's output: at the global origin, untransformed.
fn output_frame(state: &NestedOutputState) -> OutputFrame {
    OutputFrame::new(
        Point::new(0, 0),
        state.mode_px,
        state.scale,
        Transform::Normal,
    )
    .expect("a host buffer size and scale always make an output frame")
}

/// The allocator of host buffers, on the render node of `gpu` (also the GPU fixture's).
pub(crate) fn host_allocator(gpu: &GpuDevice) -> Result<HostAllocator, LaunchError> {
    host_allocator_on(gpu.info().render_node)
}

/// The allocator of host buffers on the render node `node`. It holds no GPU device, so a
/// device rebuild keeps it.
pub(crate) fn host_allocator_on(node: DrmNodeId) -> Result<HostAllocator, LaunchError> {
    let io = |e: std::io::Error| LaunchError::from(LaunchErrorKind::Io(e));
    let node = DrmNode::from_dev_id(node.as_dev()).map_err(|e| io(std::io::Error::other(e)))?;
    let path = node
        .dev_path()
        .ok_or_else(|| io(std::io::Error::other("the render node has no device path")))?;
    let file = File::options()
        .read(true)
        .write(true)
        .open(&path)
        .map_err(io)?;
    let gbm = GbmDevice::new(file).map_err(io)?;
    Ok(DmabufAllocator(GbmAllocator::new(
        gbm,
        GbmBufferFlags::RENDERING,
    )))
}

/// Runs the nested mode with the signal source created first by `app::run`. Once the
/// socket listens, every way out goes through the exit sequence.
pub(crate) fn run(cfg: LaunchConfig, signals: SessionSignals) -> Result<ExitStatus, LaunchError> {
    let host = HostConnection::connect_to_env().map_err(LaunchErrorKind::Host)?;
    let mut event_loop: EventLoop<'static, NestedApp> =
        EventLoop::try_new().map_err(LaunchErrorKind::EventLoop)?;
    let mut app = NestedApp::start(&cfg, host, event_loop.handle(), event_loop.get_signal())?;
    SessionStop::insert_sources(
        &app.handle,
        signals,
        cfg.exit_after,
        |app| &mut app.stop,
        |app| app.runtime.reap_clients(),
    )?;
    let socket = app
        .runtime
        .listen(&app.handle, cfg.socket.as_deref(), |app| &mut app.runtime)?;
    tracing::info!(socket, "listening");
    app.runtime.open_x_display(&cfg.x_sockets);
    app.runtime.import_environment(&socket, SessionKind::Nested);
    if let Err(e) = app.serve(&mut event_loop, &cfg.run, &socket) {
        tracing::error!(%e, "the session failed");
        app.stop.stop(Stop::Fatal(e));
    }
    app.exit(&mut event_loop, cfg.census_check, cfg.validation)
}

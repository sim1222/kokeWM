// SPDX-License-Identifier: GPL-3.0-or-later
//! The TTY mode: the runtime composed with the seat, the KMS device, its heads each flipped
//! on its CRTC's vblanks, VT round trips, the stats and the exit (M1a stage 4; N heads since
//! M2 B4, m2-plan 3.21-3.24).
//!
//! Start-up (after the signal source, which `app::run` creates first): wait until the seat
//! is active, open the GPU of the first render node and its renderer, and open the KMS
//! device of that GPU's primary node through the seat (every output turned off, or nothing
//! changed for `--tty-check`). `--tty-check` then checks one output's scanout and ends
//! ([`check_scanout`]). A session reads each connected connector's facts and EDID (its
//! monitor's identity and HDR sink), starts libinput on the seat, and wants of the heads
//! what `outputs.toml` asks under the command line (`start`). It configures them through
//! the one path of the outputs (`output_config::configure`, with this mode as the
//! `BackendControl`): the configurator turns the heads on one by one (`outputs`), and each
//! head's connector color is written, then its first frame (black) is committed, a modeset,
//! before the next head is made (`heads`). A head KMS refuses stays off, the others are
//! configured again, and the app still wants it (an activation tries it again); a start
//! that drives no head fails. Then the session listens, starts the `--run` clients and
//! paces each head's frames by its CRTC's vblanks (`VblankClock`), one flip pending per
//! head at most. Each head's HDR driver (`hdr`) switches its color as asked
//! (`BackendControl::set_color`, and the `--tty-hdr-toggle` times counted from the session's
//! start on the heads that can show HDR), holding that head's drawing meanwhile. The input
//! goes through the one input path (`input`); its bindings switch the VT and end the
//! session (on the exit binding's second press). The heads follow the connectors (udev's
//! events of the device, and each activation): once a change has held, a head that went is
//! turned off and one that came is configured, through the same path (`hotplug`).
//!
//! The seat pauses the session when another VT is shown: the device stops, and nothing is
//! drawn or answered; the outputs, the heads and what the app wants of them stay as they
//! are. When the seat activates it again, the device is activated with each head's desired
//! color (retried by resets; a head whose color KMS refuses falls back to SDR), each head's
//! presenter re-applies the whole state at its next commit, its HDR driver gives its output
//! the desired depth and plan (completing a switch the pause interrupted), and each output
//! is drawn in full. Then the heads the app wants and no chain drives are configured again
//! (the activation turned every connector off). `--tty-vt-roundtrip` makes the VT switches
//! itself. The keys held at the pause are released, and libinput lets the devices go until
//! the activation (`input`).
//!
//! The exit goes through `Runtime::exit`, which drops the heads (each DRM compositor turns
//! its CRTC off if the device is active), lets the KMS device go and drops it: the SDR
//! default is put back on each connector with another color state written, then the device
//! is paused. The pause keeps Smithay from writing back the KMS state it recorded at the
//! start: that commit holds every property, immutable ones included, and the kernel always
//! refuses it. Then libinput's event source is removed, which closes the input devices,
//! and the DRM event source, which drops the last hold on the DRM device and closes its fd.
//! Last, the seat's event source is removed, which closes the seat: logind puts the VT back
//! in text mode, and fbcon restores the console on every output. Every failure once the
//! mode has started (adding the event sources, listening, serving) ends it through the same
//! exit. Before that, a failed start-up, and a panic's unwinding at any time, let the device
//! go the same way as they drop it: from its opening, the device is held by
//! [`ReleasedOnDrop`].

mod arbitration;
mod auto_hdr;
mod callbacks;
mod changes;
pub(crate) mod color;
mod fd_retry;
pub(crate) mod hdr;
pub(crate) mod hdr_toggle;
pub(crate) mod heads;
mod heads_change;
pub(crate) mod hotplug;
mod input;
pub(crate) mod kms_order;
mod late_events;
pub(crate) mod outputs;
mod power;
mod roundtrip;
mod session;
mod start;
mod vrr;
mod vrr_pacing;
mod wake;

#[cfg(all(test, feature = "gpu-tests"))]
mod gpu_tests;

use std::io::{self, Write as _};
use std::ops::{Deref, DerefMut};
use std::path::Path;
use std::time::Duration;

use calloop::{EventLoop, LoopHandle, LoopSignal};
use koke_color::OutputColor;
use koke_geom::{OutputFrame, Point, Scale120, Size, Transform};
use koke_gpu::{DrmNodeId, GpuError};
use koke_resource::census::{Census, CensusSnapshot};
use koke_resource::retire::GpuPoint;
use koke_time::MonoTime;
use koke_timing::{
    ClockActions, ClockEvent, FlipAlarm, FlipLimits, FrameClock as _, GenerationChange, Grid,
    LfcCancelReason, PresentOutcome, draw_order,
};
use smithay::backend::drm::{DrmDeviceNotifier, DrmError, DrmEvent, DrmEventMetadata, DrmNode};
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::utils::Buffer;
use smithay::backend::session::libseat::LibSeatSession;
use smithay::backend::session::{Event as SessionEvent, Session as _};
use smithay::output::Output;
use smithay::reexports::drm::control::Mode as DrmMode;
use smithay::reexports::wayland_server::Display;

use super::State;
use super::actions::{self, Launcher};
use super::cli::{BackendConfig, LaunchConfig, ValidationMode};
use super::clock::MonotonicClock;
use super::clock_log;
use super::control::{BackendControl, ConfigureMode, ControlError};
use super::deadline::DeadlineTimer;
use super::debug_scene::{DebugScene, PatternColor};
use super::deferred::AppData;
use super::effects::{OutputGlasses, session_trials};
use super::entry::{LaunchError, LaunchErrorKind};
use super::env_import::SessionKind;
use super::fd_pressure::FdSample;
use super::frame_callbacks::FramePace;
use super::frame_counts::{Attempt, IterationAsks};
use super::output_config::{self, ConfigureOutputsError, Step};
use super::output_planes::{either, output_facts, plane_settings, riding, zero_copy};
use super::present_failures::{OUT_OF_FDS_FOR, Verdict};
use super::presentation::{Redraw, Shown};
use super::profiles::{OutputSettings, OutputWishes};
use super::rebuild_host::OutputsRebuild;
use super::recovery::{LostCause, Recovery, RecoveryStep, RenderDeviceFactory};
use super::redraw::{DamageCause, DamageCauses};
use super::render_device::VkRenderDeviceFactory;
use super::render_starts::{Watch, class_of};
use super::runtime::Runtime;
use super::selfcheck::{ExitStatus, changes_across_pause};
use super::stats::{FrameReport, FramesInFlight, StatsOutcome, StatsWriter, VrrLine};
use super::stop::{SessionSignals, SessionStop, Stop};
use super::supervisor::ServiceId;
use super::wake::SleepClock;
use crate::backend::tty::color::writer::PROPERTY_BLOB;
use crate::backend::tty::color::{
    ConnectorColor as _, ConnectorColorState, ConnectorColors, OnConnector, Restored,
};
use crate::backend::tty::error::TtyError;
use crate::backend::tty::input::LibinputSeat;
use crate::backend::tty::kms::{HeadState, KmsDevice, KmsSession, StartState};
use crate::backend::tty::node::{node_path, render_nodes};
use crate::backend::tty::output_choice::{ConnectorFacts, ModeFacts, OutputChoice, choose_output};
use crate::backend::tty::seat::{VtSwitch, open_seat};
use crate::backend::tty::udev::{ConnectorWatch, ConnectorsChanged};
use crate::config::ModContext;
use crate::elements::scene::SceneSnapshot;
use crate::geom_bridge::transform_from_smithay;
use crate::input::OutputId;
use crate::output::color_switch::StepResult;
use crate::output::configure::{
    ConfigureError, DesiredColor, DesiredOutputs, HeadId, KmsStep, PlanError, Power,
};
use crate::output::drm::{
    DrmPresenter, KmsScanout, ScanoutChain, ScanoutError, refused_for_session,
};
use crate::output::planes::Capture as PlaneCapture;
use crate::output::render_state::{FrameError, FrameOutcome, RENDER_FAILED, show_frame};
use crate::output::{
    InvalidateReason, OutputRenderState, OutputViewSource as _, PlaneFlags, PresentError,
};
use crate::vk_smithay::{OutputScene, VkRenderer};
use changes::HDR_PLAN_UNDONE;
use color::HdrMode;
use fd_retry::FdRetry;
use hdr::{ColorSchedule, Driven, DrivenFrame, Failing, HdrDriver, Target};
pub(crate) use heads::ScanoutPlanes;
use heads::{ChainMaker, DeviceChains, DrivenHeads, HeadsSetup};
use hotplug::{HeadScanner, HotplugParts, SessionWants, TtyHotplug};
use input::TtyInput;
use kms_order::{Admission, KmsOp, KmsOrder, OrderedColor};
use late_events::VblankTime;
use outputs::configuration::OnRefusedTest;
use outputs::{HeadFacts, KnownMonitors, TtyHeads};
use power::HeadPower;
use roundtrip::{RoundtripAction, RoundtripStep, VtRoundtrip};
use session::{SessionDue, TtySession};
use start::SessionFlags;
use wake::TtyWake;

/// When a pending flip is late (a warning) and when it counts as lost (exit code 4): longer
/// than i915's 10 s wait for an IN_FENCE.
const FLIP_LIMITS: FlipLimits = FlipLimits {
    late: Duration::from_secs(1),
    lost: Duration::from_secs(12),
};
/// Where the GPU nodes are.
const DRI_DIR: &str = "/dev/dri";
/// The refresh interval of an output mode without a refresh: 60 Hz.
const DEFAULT_REFRESH_INTERVAL: Duration = Duration::from_nanos(16_666_667);

/// The output of a TTY head: its chain behind the decorator that injects the refusals of
/// `--debug-fail-hdr-first-frame`.
pub(crate) type TtyOutput<C> = OutputRenderState<OutputScene, DrmPresenter<Failing<C>>>;

/// The TTY mode on KMS, as `run` serves it.
type KmsApp = TtyApp<KmsScanout, KmsDevice, LibSeatSession>;
/// What the TTY mode on KMS is started with.
type KmsParts = TtyParts<KmsScanout, KmsDevice, LibSeatSession>;

/// The loop data of the TTY mode.
pub(crate) struct TtyApp<C: ScanoutChain, K: KmsSession + ConnectorColors, V: VtSwitch> {
    runtime: Runtime,
    /// The driven heads. Dropped with the rest of the app by `Runtime::exit`'s
    /// `into_runtime` (each DRM compositor then turns its CRTC off if the device is active).
    heads: DrivenHeads<C>,
    /// The configurator's heads: the connected connectors, and how each is driven.
    configured: TtyHeads,
    /// What the app wants of the monitors: `outputs.toml`, the command line and the changes
    /// made while running (m2-plan 3.23, O2b; `changes`). `desired` is made of it.
    wishes: OutputWishes,
    /// The heads as hotplug changes them (`hotplug`).
    hotplug: TtyHotplug<K>,
    /// Wakes the loop when a change of the heads settles or a global of a head let go is
    /// due to be destroyed.
    hotplug_timer: DeadlineTimer<Self>,
    /// What the app wants of the heads (m2-plan 3.24): it outlives a pause, and an
    /// activation re-applies it.
    desired: DesiredOutputs,
    /// What the heads show: the configuration last carried out.
    shown: DesiredOutputs,
    /// The retries of a configuration that left heads off for want of fds (`fd_retry`).
    fd_retry: FdRetry,
    /// Wakes the loop when that configuration is tried again.
    fd_retry_timer: DeadlineTimer<Self>,
    /// Makes a head's scanout chain on the device.
    make_chain: ChainMaker<K, C>,
    /// `KmsDevice`, or the testkit's `FakeKms`. Declared after `heads`, so that an app
    /// dropped without its exit also turns the outputs off before the device is let go.
    kms: ReleasedOnDrop<K>,
    /// `LibSeatSession`, or the testkit's `FakeVt`.
    vt: V,
    /// The pacing timer: at the earliest of the heads' clocks' timers.
    pacing: DeadlineTimer<Self>,
    /// Wakes the loop at the earliest planned start of a head's render (m5a-plan T2).
    start_timer: DeadlineTimer<Self>,
    /// When the pacing timer is armed.
    pacing_at: Option<MonoTime>,
    roundtrip: Option<VtRoundtrip>,
    roundtrip_timer: DeadlineTimer<Self>,
    session: TtySession,
    /// Activation retries and the census comparison after a resume.
    session_timer: DeadlineTimer<Self>,
    /// The next `--tty-hdr-toggle` time of any head.
    hdr_timer: DeadlineTimer<Self>,
    /// What the `--debug-*` flags draw.
    debug: DebugScene,
    /// When the session started: the time of the debug scene and of the HDR schedule.
    started: MonoTime,
    /// Wakes the loop while the debug scene moves.
    animation_timer: DeadlineTimer<Self>,
    /// Wakes the loop when a batch of window operations stops waiting for sizes.
    txn_timer: DeadlineTimer<Self>,
    /// Wakes the loop for the fallback's frame callbacks (what no head paces, all of it
    /// while the session is paused).
    frame_callbacks_timer: DeadlineTimer<Self>,
    /// The seat's input devices and the input's timer.
    input: TtyInput<Self>,
    /// Wakes the loop when an idle notification is due (`after_iteration` sends it).
    idle_timer: DeadlineTimer<Self>,
    /// Wakes the loop for the policy (an answer's deadline, a ping).
    policy_timer: DeadlineTimer<Self>,
    /// Wakes the loop at the capture engine's deadline (a screen cast's frame).
    capture_timer: DeadlineTimer<Self>,
    /// Looks out for a wake from a suspend, and steps the heads' ways back (`wake`).
    suspend: TtyWake<Self>,
    stop: SessionStop,
    /// The device-loss recovery (ADR-021, m3-plan Z2).
    recovery: Recovery,
    /// Opens the renderer of the next generation after a device loss.
    devices: Box<dyn RenderDeviceFactory<Renderer = VkRenderer>>,
    /// Gives up a rebuild that flips no frame of the new device in time.
    recovery_timer: DeadlineTimer<Self>,
    /// The head whose new scene fails at a rebuild, for the tests of a failed rebuild.
    #[cfg(test)]
    rebuild_scene_fault: Option<usize>,
    /// `--debug-allow-gpu-lost`: whether `kokectl debug gpu-lost` may inject a loss.
    debug_allow_gpu_lost: bool,
    /// A head's driver fell back to SDR from the HDR the app wants of it (an activation or a
    /// resume could not show it): the app takes it once no switch runs
    /// (`follow_sdr_fallbacks`, CP-M5b-2 I4-02).
    sdr_fallbacks: bool,
    /// Wakes the loop at once when the end of an iteration left redraw requests.
    wake: LoopSignal,
    /// The frames the GPU may still render, of every head, for the stats.
    frames_in_flight: FramesInFlight,
    /// A vblank came with a realtime timestamp (warned once).
    realtime_vblanks: bool,
    /// A vblank came without a time (told once).
    vblanks_without_time: bool,
    /// The order of the KMS device's operations (m5a-plan 4.11): the heads' flips, and the
    /// VRR tries that wait for them (`vrr`).
    kms_order: KmsOrder,
    /// Each head's VRR policy (`vrr::policy`).
    vrr_policies: vrr::HeadPolicies,
    /// Wakes the loop when a head's VRR debounce or cooldown ends.
    vrr_timer: DeadlineTimer<Self>,
    auto_hdr_timer: DeadlineTimer<Self>,
    auto_hdr: auto_hdr::Policies,
    handle: LoopHandle<'static, Self>,
}

/// Whose frame a present was: a frame of the output's scene, which the pacing draws again
/// after KMS refused it, or one of the color switch's, whose refusals the HDR driver answers.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum FrameOf {
    Scene,
    Switch,
}

/// Builds the scanout chain of `--tty-check`'s output from the render state's own `Output`
/// (`OutputRenderState::try_new`).
pub(crate) type ChainBuilder<C> = Box<dyn FnOnce(&Output) -> Result<C, ScanoutError>>;

/// What the TTY mode is started with.
pub(crate) struct TtyParts<C, K: KmsSession + ConnectorColors, V> {
    /// The renderer of the first generation, opened by `devices`.
    pub(crate) vk: VkRenderer,
    /// Opens the renderer of the next generation after a device loss.
    pub(crate) devices: Box<dyn RenderDeviceFactory<Renderer = VkRenderer>>,
    pub(crate) census: Census,
    /// The connectors (the connected ones are the heads), with their EDIDs' facts.
    pub(crate) heads: Vec<HeadFacts>,
    /// Makes a head's scanout chain on the device.
    pub(crate) chains: ChainMaker<K, C>,
    /// Let go (its colors restored, then paused) if the start fails, as when the mode ends.
    pub(crate) kms: ReleasedOnDrop<K>,
    pub(crate) vt: V,
    pub(crate) limits: FlipLimits,
    /// Reads the connectors again when the device says they changed, and how long their
    /// changes wait (`hotplug`).
    pub(crate) hotplug: HotplugParts<K>,
    /// How long the machine has slept since it booted (`BootClock`; a fake in tests).
    pub(crate) sleep: Box<dyn SleepClock>,
    /// What the CRTCs' primary planes take, which `chains` reads as it makes them.
    pub(crate) scanout_planes: ScanoutPlanes,
}

/// What `--tty-check` checks: one output, its frame and the builder of its chain.
pub(crate) struct CheckParts<C, K: KmsSession + ConnectorColors> {
    pub(crate) vk: VkRenderer,
    pub(crate) census: Census,
    pub(crate) output: Output,
    pub(crate) frame: OutputFrame,
    pub(crate) chain: ChainBuilder<C>,
    /// Let go (paused) when the check ends, however it ends.
    pub(crate) kms: ReleasedOnDrop<K>,
}

impl<C: ScanoutChain + 'static, K: KmsSession + ConnectorColors + 'static, V: VtSwitch + 'static>
    TtyApp<C, K, V>
{
    /// Starts the TTY mode on `parts` up to its outputs (start-up step 9 of `run`): the
    /// display, the configuration, what the app wants of the heads, and the heads
    /// configured (each one's color written and its first frame committed), with the
    /// display and maintenance sources and the stats.
    pub(crate) fn start(
        cfg: &LaunchConfig,
        parts: TtyParts<C, K, V>,
        handle: LoopHandle<'static, Self>,
        signal: LoopSignal,
    ) -> Result<Self, LaunchError> {
        let BackendConfig::Tty {
            vt_roundtrip,
            ref connector,
            scale,
            ref color,
            ..
        } = cfg.backend
        else {
            unreachable!("app::run starts the TTY mode for --backend tty only");
        };
        let TtyParts {
            vk,
            devices,
            census,
            heads,
            chains,
            kms,
            vt,
            limits,
            hotplug,
            sleep,
            scanout_planes,
        } = parts;
        let display =
            Display::<State>::new().map_err(|e| LaunchErrorKind::Io(io::Error::other(e)))?;
        let dh = display.handle();
        let mut state = State::new(&dh, census.clone());
        state
            .advertise_dmabuf(vk.main_device(), &vk.dmabuf_formats())
            .map_err(LaunchErrorKind::Io)?;
        state.offer_explicit_sync_on(vk.gpu().info().render_node);
        let mut runtime = Runtime::new(display, state, vk, census.clone());
        runtime.state_mut().set_font_dir(cfg.font_dir.clone());
        runtime.start_config(&handle, |app| &mut app.runtime, &cfg.dirs, ModContext::Tty)?;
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
        let started = runtime.now();
        let input = TtyInput::new(&handle, runtime.state().config().input.devices());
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
            .map_err(LaunchErrorKind::Io)?;

        let configured = TtyHeads::new(&heads);
        let flags = SessionFlags {
            connector: connector.as_deref(),
            scale,
            hdr: color.hdr.mode_at(Duration::ZERO) == HdrMode::On,
        };
        let wishes = start::wanted(
            &heads,
            configured.heads(),
            cfg.dirs.config.as_deref(),
            &flags,
        )?;
        // HDR in a mode the rules allow (m5b-plan H1a), from heads that show nothing yet.
        let desired = output_config::hdr_modes(
            &wishes.desired(configured.heads()),
            &DesiredOutputs::default(),
            configured.heads(),
            &output_config::rules(&runtime.state().config().outputs),
        );
        let global_linger = hotplug.global_linger;
        let hotplug = TtyHotplug::new(hotplug, &heads, SessionWants::new(&flags));
        let heads: DrivenHeads<C> = DrivenHeads::new(HeadsSetup {
            facts: heads,
            toggles: color.hdr.clone(),
            fail_first_frame: color.fail_first_frame,
            limits,
            stats,
            census,
            display: dh,
            global_linger,
            scanout_planes,
        });
        // The debug HDR pattern is made for the first head the app wants in HDR.
        let pattern = configured
            .heads()
            .iter()
            .filter_map(|head| Some((head.id, desired.get(head.id).filter(|o| o.enabled)?)))
            .map(|(head, wanted)| heads.colors(head, wanted.color))
            .find(|colors| colors.hdr().is_some())
            .map_or_else(PatternColor::nominal, |colors| pattern_color(&colors));
        let mut app = Self {
            runtime,
            heads,
            configured,
            wishes,
            hotplug,
            hotplug_timer: DeadlineTimer::new(handle.clone(), Self::on_hotplug_timer),
            desired: desired.clone(),
            shown: DesiredOutputs::default(),
            fd_retry: FdRetry::default(),
            fd_retry_timer: DeadlineTimer::new(handle.clone(), Self::on_fd_retry_timer),
            make_chain: chains,
            kms,
            vt,
            pacing: DeadlineTimer::new(handle.clone(), Self::on_pacing_timer),
            start_timer: DeadlineTimer::new(handle.clone(), Self::on_start_timer),
            pacing_at: None,
            roundtrip: vt_roundtrip
                .map(|(vt, after, switches)| VtRoundtrip::new(vt, after, switches)),
            roundtrip_timer: DeadlineTimer::new(handle.clone(), Self::on_roundtrip_timer),
            session: TtySession::new(),
            session_timer: DeadlineTimer::new(handle.clone(), Self::on_session_timer),
            hdr_timer: DeadlineTimer::new(handle.clone(), Self::on_hdr_timer),
            debug: DebugScene::new(&cfg.debug, pattern),
            started,
            animation_timer: DeadlineTimer::new(handle.clone(), Self::on_animation_timer),
            txn_timer: DeadlineTimer::new(handle.clone(), Self::on_txn_timer),
            frame_callbacks_timer: DeadlineTimer::new(
                handle.clone(),
                Self::on_frame_callbacks_timer,
            ),
            input,
            idle_timer: DeadlineTimer::new(handle.clone(), Self::on_idle_timer),
            policy_timer: DeadlineTimer::new(handle.clone(), Self::on_policy_timer),
            capture_timer: DeadlineTimer::new(handle.clone(), Self::on_capture_timer),
            suspend: TtyWake::new(
                sleep,
                DeadlineTimer::new(handle.clone(), Self::on_wake_timer),
            ),
            wake: signal.clone(),
            stop: SessionStop::new(cfg, signal),
            recovery: Recovery::new(cfg.recovery),
            devices,
            recovery_timer: DeadlineTimer::new(handle.clone(), Self::on_recovery_timer),
            #[cfg(test)]
            rebuild_scene_fault: None,
            debug_allow_gpu_lost: cfg.debug_allow_gpu_lost,
            sdr_fallbacks: false,
            frames_in_flight: FramesInFlight::default(),
            realtime_vblanks: false,
            vblanks_without_time: false,
            kms_order: KmsOrder::new(),
            vrr_policies: vrr::HeadPolicies::default(),
            vrr_timer: DeadlineTimer::new(handle.clone(), Self::on_vrr_timer),
            auto_hdr_timer: DeadlineTimer::new(handle.clone(), Self::on_auto_hdr_timer),
            auto_hdr: auto_hdr::Policies::new(color.manual_hdr),
            handle,
        };
        app.configure_at_start(desired)?;
        let now = app.runtime.now();
        app.arm_roundtrip(now);
        app.arm_animation(now);
        app.arm_hdr_toggle(now);
        Ok(app)
    }

    /// Configures the heads as `desired` says (from none, [`configure_wanted`]). Fails if no
    /// head is driven.
    ///
    /// [`configure_wanted`]: Self::configure_wanted
    fn configure_at_start(&mut self, desired: DesiredOutputs) -> Result<(), LaunchError> {
        let last_refusal = self.configure_wanted(desired);
        if self.heads.is_empty() {
            let why = last_refusal.unwrap_or_else(|| "no head is connected and enabled".into());
            return Err(LaunchErrorKind::NoOutput(why).into());
        }
        Ok(())
    }

    /// Configures the heads from what they show to `desired`. A head KMS refuses stays off
    /// (a WARN; the app still wants it), and the others are configured again; so does a head
    /// that could not be lit for want of fds, and the configuration is tried again
    /// (`fd_retry`, which tells the run of such refusals); HDR above the rules' refresh is
    /// SDR (a WARN). A color or power the backend refuses is no longer wanted
    /// (`unwish_refused`), and HDR refused in the mode chosen for it (m5b-plan H1a) is undone
    /// whole: the head is configured again in the mode SDR asks (a WARN). Returns why the
    /// last head was refused, if one was.
    fn configure_wanted(&mut self, mut desired: DesiredOutputs) -> Option<String> {
        let mut last_refusal = None;
        let mut out_of_fds = Vec::new();
        loop {
            let wanted = self.desired.clone();
            match self.configure_heads(&desired, &wanted, OnRefusedTest::HeadByHead) {
                Ok(configured) => {
                    self.shown = configured.shown;
                    let refused_hdr: Vec<HeadId> = configured
                        .refused
                        .iter()
                        .filter(|r| matches!(r.step, Step::Color(DesiredColor::Hdr(_))))
                        .map(|r| r.head)
                        .collect();
                    let _ = self.unwish_refused(configured.refused);
                    // HDR refused in the mode chosen for it (m5b-plan H1a) is undone whole
                    // (ADR-029 decision 35): the head goes back to the mode SDR asks.
                    let mut again = false;
                    for head in refused_hdr {
                        let Some(&want) = self.desired.get(head) else {
                            continue;
                        };
                        if desired.get(head).is_some_and(|d| d.mode != want.mode) {
                            tracing::warn!(
                                connector = %self.name_of(head),
                                to_refresh_mhz = want.mode.refresh_mhz,
                                "{HDR_PLAN_UNDONE}"
                            );
                            desired.set(head, want);
                            again = true;
                        }
                    }
                    if !again {
                        break;
                    }
                }
                Err(ConfigureOutputsError::Rules(error @ PlanError::HdrRefresh { head, .. })) => {
                    tracing::warn!(
                        connector = head.0,
                        %error,
                        "HDR is wanted of the head above the refresh the rules allow; \
                         driving it in SDR"
                    );
                    for wanted in [&mut desired, &mut self.desired] {
                        if let Some(mut output) = wanted.get(head).copied() {
                            output.color = DesiredColor::Sdr;
                            wanted.set(head, output);
                        }
                    }
                    // So that what the app wants keeps it in SDR when it is made again.
                    if let Some(h) = self.configured.heads().iter().find(|h| h.id == head) {
                        let sdr = OutputSettings {
                            hdr: Some(false),
                            ..OutputSettings::default()
                        };
                        self.wishes.change_session(&h.identity, sdr);
                    }
                }
                Err(ConfigureOutputsError::Modes(ControlError::Configure(e))) => {
                    let head = match &e {
                        ConfigureError::Refused { head, .. }
                        | ConfigureError::RollbackFailed { head, .. }
                        | ConfigureError::UnknownMode { head, .. }
                        | ConfigureError::OutOfFds { head, .. } => *head,
                        ConfigureError::UnknownHead(head) | ConfigureError::NoCrtc(head) => *head,
                        // Not asked of a start, which drives the heads one at a time when the
                        // TEST is refused (`OnRefusedTest::HeadByHead`).
                        ConfigureError::TestRefused { .. } => {
                            last_refusal = Some(e.to_string());
                            break;
                        }
                    };
                    if matches!(e, ConfigureError::Refused { .. })
                        && let Some(mut output) = desired.get(head).copied()
                        && output.color == DesiredColor::Sdr10
                    {
                        tracing::warn!(connector = head.0, %e, "10-bit SDR refused, retrying with 8-bit SDR");
                        output.color = DesiredColor::Sdr;
                        desired.set(head, output);
                        self.desired.set(head, output);
                        if let Some(identity) = self.identity_of(head) {
                            self.wishes = self.wishes.without_sdr10(&identity);
                        }
                        continue;
                    }
                    if matches!(e, ConfigureError::OutOfFds { .. }) {
                        tracing::debug!(connector = head.0, %e, "the head cannot be lit for want of fds; it stays off for now");
                        out_of_fds.push(head);
                    } else {
                        tracing::warn!(connector = head.0, %e, "the head cannot be driven; it stays off");
                    }
                    let Some(mut output) = desired.get(head).copied() else {
                        break;
                    };
                    output.enabled = false;
                    desired.set(head, output);
                    last_refusal = Some(e.to_string());
                }
                Err(e @ ConfigureOutputsError::Modes(_)) => {
                    last_refusal = Some(e.to_string());
                    break;
                }
            }
        }
        self.follow_fd_refusals(&out_of_fds);
        last_refusal
    }

    /// `DrmEvent::VBlank` of `crtc`: the flip of its head's queued frame, if it is one. Its
    /// stats line is written, the waiting clients are answered and the damage left is
    /// drawn. While stopping, the flip is only taken. The late event of a chain let go on the
    /// CRTC with its flip pending is dropped (`late_events`); one without a time is timed by
    /// `now`.
    pub(crate) fn on_vblank(&mut self, crtc: u32, meta: Option<DrmEventMetadata>) {
        let time = VblankTime::of(meta.map(|m| m.time));
        let sequence = meta
            .map(|m| m.sequence)
            .filter(|_| time != VblankTime::None);
        tracing::trace!(crtc, ?time, ?sequence, "a vblank");
        if let Some(owed) = self.heads.late_event(crtc, time.monotonic()) {
            self.log_late_event(crtc, time, owed);
            return;
        }
        let Some(head) = self.heads.on_crtc(crtc) else {
            tracing::debug!(crtc, "a vblank of a CRTC no head drives");
            return;
        };
        if self.stale_after_wake(head, time.monotonic()) {
            return;
        }
        let Some(h) = self.heads.get_mut(head) else {
            return;
        };
        let is_repeat = h.output.presenter().repeat_pending();
        let frame = match h.output.presenter_mut().flipped() {
            Ok(Some(frame)) => frame,
            // A stale vblank (the presenter logs it).
            Ok(None) => return,
            Err(e) => {
                h.recent.flip_failed();
                self.vrr_present_failed(head);
                tracing::warn!(%e, "cannot take a flip");
                return;
            }
        };
        let received = self.runtime.now();
        if !is_repeat {
            h.planes.flipped(frame.frame.id);
            h.recent
                .flipped(frame.frame.id, time.monotonic(), received, frame.vrr);
        }
        self.kms_order.flip_done(crtc);
        let (frame, output, async_flip) = (frame.frame, h.id, frame.async_flip);
        if !is_repeat && self.recovery.deadline().is_some() {
            self.recovery.flipped(output, frame);
            self.arm_recovery_timer();
        }
        if self.stop.is_stopping() {
            return;
        }
        let now = self.runtime.now();
        // The flip is taken: unless the GPU is lost, the pacing is told of it all the same. A
        // frame without GPU work has nothing to finish.
        let gpu_done = match frame.gpu_work {
            None => Some(true),
            Some(point) => match self.runtime.completed() {
                Ok(completed) => Some(completed >= point),
                Err(e) => {
                    self.gpu_failed(e);
                    if self.stop.is_stopping() {
                        return;
                    }
                    None
                }
            },
        };
        // Done is no proof: the GPU may have finished between the flip and now.
        if gpu_done == Some(false) {
            tracing::error!(
                frame = frame.id.0,
                point = frame.gpu_work.map(|p| p.get()),
                "flipped before the GPU finished the frame"
            );
        }
        let t = self.flip_time(time, now);
        self.vrr_flip_completed(head, t, sequence, is_repeat);
        let desired_vrr = self.heads.vrr(head).is_some_and(vrr::HeadVrr::wanted);
        // The flip may have applied VRR, or let it go: the clock paces by it, and the frame
        // is told at its refresh.
        self.pace_vrr(head);
        let Some(h) = self.heads.get_mut(head) else {
            return;
        };
        let decision = if is_repeat {
            h.clock.complete_flip(t, now)
        } else {
            if std::mem::take(&mut h.locked_flip) {
                self.runtime.state_mut().lock_frame_shown(h.id);
            }
            if let Some(epoch) = h.flip_epoch.take()
                && let Some(shows) = h.color_shown(epoch)
            {
                self.runtime.state_mut().output_color_presented(h.id, shows);
            }
            let runtime = &self.runtime;
            h.recent.settle(|point| runtime.frame_times(point));
            // The flip tells the frame's GPU time, from its submission to the completion the
            // loop saw: the estimate's sample (m5a-plan 4.7, J-2201).
            h.starts.flipped(
                t,
                frame.gpu_work.map(|point| runtime.frame_times(point)),
                frame.gpu_work.and_then(|point| runtime.seen_done(point)),
            );
            if let Some(stats) = &mut h.stats {
                stats.gpu_times(|point| runtime.frame_times(point));
                stats.gpu_done_seen(|point| runtime.seen_done(point));
                let vrr = h.output.presenter().vrr();
                stats.vrr_at_flip(VrrLine {
                    desired: desired_vrr,
                    prepared: vrr.prepared,
                    queued: vrr.queued.is_some_and(|(on, _)| on),
                    applied: vrr.applied == Some(true),
                });
                stats.vblank(t, sequence, h.clock.has_work(), gpu_done);
            }
            let shown = Shown::vblank(
                t,
                refresh_interval(h.output.output()),
                sequence.map_or(0, u64::from),
                matches!(time, VblankTime::Monotonic(_)),
            );
            let shown = match h.clock.grid() {
                Grid::Variable { shortest, .. } => shown.at_variable_refresh(shortest),
                Grid::Fixed { .. } => shown,
            }
            .with_async_flip(async_flip, received);
            let settled = h.recent.take_settled();
            let state = self.runtime.state_mut();
            state.frame_shown(h.id, frame.id, shown);
            state.effects_frames_settled(h.id, &settled);
            h.callbacks
                .completed(&mut h.clock, async_flip, shown.time, now)
        };
        let held = h.hdr.held();
        self.session.flipped(now);
        self.arm_session_timer();
        self.apply(head, decision);
        self.pace_vrr(head);
        if held {
            let driven = self.drive(head, |hdr, t| hdr.flipped(t));
            self.carry_out(head, driven);
        }
        self.turn_off_at_flip(head);
        self.flipped_after_wake(head);
        // The tries that waited for the flip, and one the flip made due.
        self.run_kms_order();
        self.step_vrr(head);
    }

    /// The log of a vblank of `crtc` dropped as the late event of a chain let go on it, `owed`
    /// more still owed: at INFO for the first the head driving the CRTC dropped since its
    /// adoption, else (and while no head drives it) at DEBUG.
    fn log_late_event(&self, crtc: u32, time: VblankTime, owed: u32) {
        const LATE: &str = "a late vblank of the chain that drove the CRTC before";
        let stamp = match time {
            VblankTime::Monotonic(t) => format!("{:?}", t.since_origin()),
            VblankTime::Realtime => "realtime".to_owned(),
            VblankTime::None => "none".to_owned(),
        };
        let Some(h) = self
            .heads
            .on_crtc(crtc)
            .and_then(|head| self.heads.get(head))
        else {
            tracing::debug!(crtc, %stamp, owed, "{LATE}; no head drives the CRTC");
            return;
        };
        let adopted = h.adopted.since_origin();
        if h.late_dropped == 1 {
            tracing::info!(connector = %h.name, crtc, %stamp, ?adopted, owed, "{LATE}");
        } else {
            tracing::debug!(connector = %h.name, crtc, %stamp, ?adopted, owed, "{LATE}");
        }
    }

    /// `DrmEvent::Error`: an interrupted read of the events is let go; any other failure of
    /// the DRM device ends the session (exit code 1).
    pub(crate) fn on_drm_error(&mut self, e: DrmError) {
        if let DrmError::Access(access) = &e
            && matches!(
                access.source.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            )
        {
            tracing::debug!(%e, "reading the DRM events was interrupted");
            return;
        }
        tracing::error!(%e, "the DRM device failed");
        self.stop
            .stop(Stop::Fatal(LaunchErrorKind::Tty(TtyError::Drm(e)).into()));
    }

    /// A pause or an activation of the seat session. While stopping, only the device is
    /// paused or activated.
    pub(crate) fn on_session(&mut self, event: SessionEvent) {
        match event {
            SessionEvent::PauseSession => self.pause(),
            SessionEvent::ActivateSession => self.activate(),
        }
    }

    /// Another VT is shown: the device stops, what the session and the VT round trip had due
    /// is cancelled (also while stopping), and nothing is drawn or answered until the
    /// session is active again. A flip queued before stays watched (its event still comes).
    /// The outputs, the heads and what the app wants of them stay as they are.
    fn pause(&mut self) {
        self.runtime.state_mut().agent_display_failed();
        self.kms.pause();
        self.kms_order.paused();
        for (_, h) in self.heads.iter_mut() {
            let state = self.runtime.state_mut();
            state.set_output_paced(h.id, false);
            state.set_output_lit(h.id, false);
            h.color_at_pause = *self.kms.written_on(h.connector);
        }
        let census = self.settled_census();
        let n = self.session.paused(census);
        tracing::info!(n, "session paused");
        self.arm_session_timer();
        if let Some(roundtrip) = &mut self.roundtrip {
            roundtrip.on_pause();
        }
        self.arm(|app| &mut app.roundtrip_timer, None);
        self.runtime.state_mut().session_pausing();
        self.input_paused();
        if self.stop.is_stopping() {
            return;
        }
        for head in self.heads.ids() {
            let driven = self.drive(head, |hdr, t| hdr.paused(t));
            let now = self.runtime.now();
            self.vrr_transition(head, LfcCancelReason::PausedOrHeld);
            let Some(h) = self.heads.get_mut(head) else {
                continue;
            };
            h.recent.reset_timing(now);
            h.starts.change(GenerationChange::Pause);
            let decision = h.clock.handle(ClockEvent::Pause, now);
            self.apply(head, decision);
            self.carry_out(head, driven);
        }
    }

    /// The session is active again: the device is activated (by a reset once an activation
    /// failed, as a retry would) with each head's desired color, then the heads resume.
    fn activate(&mut self) {
        if self.session.is_active() {
            tracing::debug!("the session is active already");
            return;
        }
        self.input_activated();
        let colors = self.desired_colors();
        let activated = if self.session.activates_by_reset() {
            self.kms.reset(&colors)
        } else {
            self.kms.activate(&colors)
        };
        self.activation_ended(activated);
    }

    /// Each head's connector and its desired color state, for an activation.
    fn desired_colors(&self) -> Vec<(u32, ConnectorColorState)> {
        self.heads
            .iter()
            .map(|(_, h)| (h.connector, *h.hdr.desired().connector()))
            .collect()
    }

    /// An activation (or a reset retrying it) ended with `result`: the heads resume, or the
    /// activation is retried (a head whose color KMS refused with SDR), or, once the
    /// retries are spent, the session ends.
    fn activation_ended(&mut self, result: Result<(), TtyError>) {
        let e = match result {
            Ok(()) => return self.resumed(),
            Err(e) => e,
        };
        if let TtyError::HeadColor { connector, source } = &e
            && hdr::apply_failure(source) == StepResult::Failed
            && let Some(head) = self.heads.of_connector(*connector)
            && let Some(h) = self.heads.get_mut(head)
            && h.hdr.fall_back_to_sdr()
        {
            tracing::warn!(%e, "the desired color cannot be written; activating with SDR");
            self.sdr_fallbacks = true;
        }
        if self.stop.is_stopping() {
            tracing::warn!(%e, "cannot activate the KMS device while exiting");
            return;
        }
        let now = self.runtime.now();
        match self.session.activation_failed(now) {
            Some(retry) => {
                tracing::warn!(
                    %e,
                    retry_in_ms = retry.saturating_duration_since(now).as_millis(),
                    "activating the KMS device failed; retrying"
                );
                self.arm_session_timer();
            }
            None => {
                tracing::error!(%e, "activating the KMS device failed; giving up");
                self.stop.stop(Stop::Fatal(LaunchErrorKind::Tty(e).into()));
            }
        }
    }

    /// The device is active again: each head's presenter re-applies the whole state at its
    /// next commit, each output is drawn in full (after a flip still pending), the heads the
    /// app wants and no chain drives are configured again, and the VT round trip is armed
    /// again. A head powered off stays off (`power`).
    fn resumed(&mut self) {
        let n = self.session.activated();
        self.kms_order.activated();
        self.heads.every_crtc_turned_off();
        self.arm_session_timer();
        self.flips_can_come();
        if self.stop.is_stopping() {
            tracing::info!(n, "session activated while exiting");
            return;
        }
        for head in self.heads.ids() {
            let Some(h) = self.heads.get_mut(head) else {
                continue;
            };
            // A head powered off stays off (the activation turned its CRTC off, which retires
            // what its planes held): powering it on resumes it.
            if h.power != HeadPower::On {
                h.power = HeadPower::Off;
                h.turned_off();
                // One still turning off at its flip is off now.
                let id = h.id;
                self.runtime.state_mut().set_output_powered(id, false);
                continue;
            }
            let id = h.id;
            self.runtime.state_mut().set_output_paced(id, true);
            if let Err(e) = h.output.presenter_mut().resume() {
                tracing::error!(%e, connector = %h.name, "the output cannot be resumed");
                self.stop
                    .stop(Stop::Fatal(LaunchErrorKind::Resume(e).into()));
                return;
            }
            h.output
                .invalidate_render_state(InvalidateReason::SessionResumed);
            self.runtime.state_mut().set_output_lit(id, true);
            let driven = self.drive(head, |hdr, t| hdr.resumed(t));
            let now = self.runtime.now();
            self.vrr_transition(head, LfcCancelReason::PausedOrHeld);
            let Some(h) = self.heads.get_mut(head) else {
                continue;
            };
            let flip_pending = h.output.presenter_mut().flip_pending();
            h.recent.reset_timing(now);
            h.starts.change(GenerationChange::Resume);
            let decision = h.clock.handle(ClockEvent::Resume { flip_pending }, now);
            self.apply(head, decision);
            self.carry_out(head, driven);
        }
        self.reapply_desired();
        self.follow_sdr_fallbacks();
        // The connectors may have changed while another VT was shown.
        self.scan_heads();
        // The activation turned every CRTC off: the heads' first modesets carry their VRR,
        // and the tries kept over the pause are asked again.
        self.run_kms_order();
        self.step_every_vrr();
        let now = self.runtime.now();
        self.arm_roundtrip(now);
        self.arm_animation(now);
        tracing::info!(n, "session activated");
    }

    /// Configures the heads from what they show to what the app wants (after an
    /// activation, which turned every connector off: the heads no chain drives; and what a
    /// reload of `outputs.toml` asked while the session was paused), laying the outputs out
    /// again if the layout changed.
    fn reapply_desired(&mut self) {
        if self.shown == self.desired {
            return;
        }
        let desired = self.desired.clone();
        match self.configure_heads(&desired, &desired, OnRefusedTest::HeadByHead) {
            Ok(configured) => {
                self.shown = configured.shown;
                if configured.relayout {
                    self.lay_out_heads();
                }
            }
            Err(e) => tracing::warn!(%e, "the heads cannot be driven as wanted"),
        }
    }

    /// An idle notification is due: `after_iteration` sends it and arms the timer again.
    fn on_idle_timer(&mut self) {
        self.idle_timer.fired();
    }

    /// The pacing timer fired: the heads whose clocks' timers are due are told.
    fn on_pacing_timer(&mut self) {
        self.pacing.fired();
        let now = self.runtime.now();
        let due = self.pacing_at.take().map_or(now, |at| at.max(now));
        for head in self.heads.ids() {
            let Some(h) = self.heads.get_mut(head) else {
                continue;
            };
            if !h.timer.is_some_and(|at| at <= due) {
                continue;
            }
            h.timer = None;
            let decision = h.clock.handle(ClockEvent::Timer, now);
            self.apply(head, decision);
            self.retry_first_frame(head);
        }
        self.arm_pacing();
    }

    /// Makes again the step of `head`'s color switch that failed for want of fds (its first
    /// frame, or the rollback's SetFormat), once its clock's retry delay passed, as a failed
    /// present of the app's own is retried (judgment-log J-10122; H1-5; W8-R3#3(b)).
    fn retry_first_frame(&mut self, head: HeadId) {
        if self.stop.is_stopping() {
            return;
        }
        let Some(h) = self.heads.get(head) else {
            return;
        };
        if !h.hdr.first_frame_waits() || h.clock.retrying() {
            return;
        }
        let driven = self.drive(head, |hdr, t| hdr.retry_first(t));
        self.carry_out(head, driven);
    }

    /// A head's planned start came: the loop iteration it ends with draws it
    /// (`after_iteration`).
    fn on_start_timer(&mut self) {
        self.start_timer.fired();
    }

    /// Arms the start timer at the earliest planned start of the heads' renders still to
    /// come now.
    fn arm_starts(&mut self) {
        let now = self.runtime.now();
        self.arm_starts_after(now);
    }

    /// Arms the start timer at the earliest planned start of the heads' renders after
    /// `scanned_at`, when the loop last looked for the starts due: one that passed since
    /// (while another head drew) fires at the next dispatch, which draws it; one due by then
    /// and held (a present the device's order keeps, a recovery) is what holds it to wake
    /// (cp-m5a-4-review G1-1).
    fn arm_starts_after(&mut self, scanned_at: MonoTime) {
        let deadline = self
            .heads
            .iter()
            .filter_map(|(_, h)| h.starts.waits_until(scanned_at))
            .min();
        self.arm(|app| &mut app.start_timer, deadline);
    }

    /// Arms the pacing timer at the earliest of the heads' clocks' timers.
    fn arm_pacing(&mut self) {
        let deadline = self.heads.iter().filter_map(|(_, h)| h.timer).min();
        self.pacing_at = deadline;
        self.arm(|app| &mut app.pacing, deadline);
    }

    /// The VT round trip's timer fired: a switch to the other VT, or the stop after the
    /// last return. Only an active session that is not stopping acts on it, so the session
    /// ends on its own VT.
    fn on_roundtrip_timer(&mut self) {
        self.roundtrip_timer.fired();
        if self.stop.is_stopping() || !self.session.is_active() {
            return;
        }
        let now = self.runtime.now();
        let Some(action) = self.roundtrip.as_mut().and_then(|r| r.on_timer(now)) else {
            return;
        };
        match action {
            RoundtripAction::SwitchTo(vt) => {
                // `n` is the active period's number, 1 for the start's.
                let n = self.session.resumes() + 1;
                tracing::info!(vt, n, "switching to VT");
                if let Err(e) = self.vt.switch_vt(vt) {
                    tracing::warn!(%e, "the VT switch failed");
                }
            }
            RoundtripAction::Stop => {
                tracing::info!("the VT round trips are done");
                self.stop.stop(Stop::Requested);
            }
        }
    }

    /// The debug scene's timer fired: the loop iteration it ends with draws the scene again
    /// (`after_iteration`), and the timer is armed for the next tick.
    fn on_animation_timer(&mut self) {
        self.animation_timer.fired();
        let now = self.runtime.now();
        self.arm_animation(now);
    }

    /// The policy's deadline came: what is due applies, and the input it held goes on (what
    /// that asks of the backend is carried out, and a binding it holds down repeats).
    fn on_policy_timer(&mut self) {
        self.policy_timer.fired();
        self.runtime.state_mut().policy_due();
        self.after_input();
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

    /// Arms the debug scene's timer a tick after `now` while the scene moves and the
    /// session is active and not stopping (a pause lets it go when it fires next, and the
    /// resume arms it again).
    fn arm_animation(&mut self, now: MonoTime) {
        let tick =
            (self.debug.is_animated() && self.session.is_active() && !self.stop.is_stopping())
                .then(|| now.checked_add(DebugScene::TICK))
                .flatten();
        self.arm(|app| &mut app.animation_timer, tick);
    }

    /// The HDR schedule's timer fired: each head's driver asks for the choice of the time
    /// (a head powered off skips it), and the timer is armed for the next toggle. While
    /// stopping nothing changes.
    fn on_hdr_timer(&mut self) {
        self.hdr_timer.fired();
        if self.stop.is_stopping() {
            return;
        }
        let now = self.runtime.now();
        let since_start = now.saturating_duration_since(self.started);
        for head in self.heads.ids() {
            if !self.head_on(head) {
                continue;
            }
            let driven = self.drive(head, |hdr, t| hdr.follow_schedule(since_start, t));
            self.carry_out(head, driven);
        }
        self.arm_hdr_toggle(now);
    }

    /// Arms the HDR schedule's timer at the heads' next toggle after `now`, if any.
    fn arm_hdr_toggle(&mut self, now: MonoTime) {
        let since_start = now.saturating_duration_since(self.started);
        let next = self
            .heads
            .iter()
            .filter_map(|(_, h)| h.hdr.colors().next_toggle(since_start))
            .min()
            .and_then(|at| self.started.checked_add(at));
        self.arm(|app| &mut app.hdr_timer, next);
    }

    /// Calls `f` with `head`'s HDR driver and its target: its output, the renderer, its
    /// connector's color and its output's scene now. `None` for a head that is not driven.
    fn drive<F, T>(&mut self, head: HeadId, f: F) -> Option<T>
    where
        F: FnOnce(
            &mut HdrDriver,
            &mut Target<
                '_,
                OutputScene,
                Failing<C>,
                VkRenderer,
                OrderedColor<'_, OnConnector<'_, K>>,
            >,
        ) -> T,
    {
        self.drive_for(head, None, f)
    }

    /// Like [`Self::drive`], with the output's scene for the frame of `target` (the target
    /// presentation time its clock gave: ADR-006 decision 2). A color operation has no
    /// clock target and always uses ordinary submission.
    fn drive_for<F, T>(&mut self, head: HeadId, target: Option<MonoTime>, f: F) -> Option<T>
    where
        F: FnOnce(
            &mut HdrDriver,
            &mut Target<
                '_,
                OutputScene,
                Failing<C>,
                VkRenderer,
                OrderedColor<'_, OnConnector<'_, K>>,
            >,
        ) -> T,
    {
        let now = self.runtime.now();
        let id = self.heads.get(head)?.id;
        // What the attempt shows first (its stats' `t_client_commit=`, `t_input=`): the
        // client commits applied before its scene is taken, also those an answer of the
        // frame callbacks let go in this iteration (cp-m5a-4-review G1-4).
        let commit = self.runtime.state_mut().take_client_commit(id);
        if let (Some(stats), Some(commit)) = (&mut self.heads.get_mut(head)?.stats, commit) {
            stats.shows_first(commit);
        }
        let mut scene = self.scene(head, now, target.unwrap_or(now))?;
        let capture = either(
            self.runtime.state().capture_on_output(id),
            riding(&scene.captures),
        );
        let h = self.heads.get_mut(head)?;
        let depth = h.output.presenter_mut().depth();
        let cursor_plane = h.output.presenter_mut().cursor_plane();
        let mut facts = output_facts(
            h.output.encode(),
            depth,
            transform_from_smithay(h.output.output().current_transform()),
            capture,
            scene.lock.is_some(),
            cursor_plane,
            h.output.cursor_rest(),
        );
        // A cursor-only update waits for the content: a frame that would change only the
        // cursor plane is dropped (m5a-plan 3 の 16).
        facts.cursor_plane_hdr_verified = h.output.presenter().hdr_cursor_verified();
        facts.cursor_throttled = h.clock.holds_cursor();
        // The capture indicator's badge and a pick's cover are drawn on the composited
        // scanout (m6-plan 4.12, 4.6).
        facts.indicator = scene.indicator.is_some() || !scene.scanout_shapes.is_empty();
        // The planes the configuration lets the policy try (`[scanout]`, `[cursor] plane`),
        // read on each frame so that a reload takes from the next one.
        facts.settings = plane_settings(self.runtime.state().config());
        let frame = *h.output.frame();
        let planes = h
            .planes
            .wish(&facts, h.hdr.drawing_color(), &mut scene, &frame, now);
        h.prepare_immediate(self.runtime.state(), now, target.is_some());
        let mut on = (*self.kms).on(h.connector);
        // A switch's color commits go in the device's order (m5a-plan 4.11).
        let mut color = OrderedColor::new(&mut on, &mut self.kms_order, h.crtc);
        let mut target = Target {
            output: &mut h.output,
            renderer: self.runtime.renderer_mut(),
            kms: &mut color,
            scene: &scene,
            client_commit: commit.map(|c| c.at),
            planes,
            clock: &MonotonicClock,
            at_fd_limit,
        };
        let result = f(&mut h.hdr, &mut target);
        h.output.presenter_mut().disarm_async_next();
        Some(result)
    }

    /// Carries out what `head`'s HDR driver did: its clock holds the output while the
    /// driver does, the frames it presented are paced and counted as the app's own, and a
    /// fatal end of a switch stops the session (exit code 4).
    fn carry_out(&mut self, head: HeadId, driven: Option<Driven>) {
        let Some(driven) = driven else {
            return;
        };
        let now = self.runtime.now();
        if let Some(h) = self.heads.get_mut(head)
            && h.hdr.held()
            && !h.clock.is_held()
        {
            let decision = h.clock.handle(ClockEvent::Hold, now);
            self.vrr_transition(head, LfcCancelReason::PausedOrHeld);
            self.apply(head, decision);
        }
        for frame in driven.frames {
            self.presented(head, frame, FrameOf::Switch);
        }
        if driven.waits_for_fds
            && let Some(h) = self.heads.get_mut(head)
        {
            // A step with no frame waits for fds (the rollback's SetFormat): the clock backs
            // off as from a present that failed for want of fds, whose retry makes it again
            // (`retry_first_frame`), and the run of failures counts it (W8-R3#3(b)).
            let decision = h
                .clock
                .handle(ClockEvent::Presented(PresentOutcome::Failed), now);
            self.present_failure_counted(head, true, now);
            self.apply(head, decision);
        }
        if let Some(h) = self.heads.get_mut(head)
            && !h.hdr.held()
            && h.clock.is_held()
        {
            let decision = h.clock.handle(ClockEvent::Release, now);
            self.apply(head, decision);
            self.vrr_after_color_switch(head);
            if self
                .heads
                .get(head)
                .is_some_and(|h| h.hdr.hdr_to_keep().is_some())
            {
                self.follow_driven_colors();
            }
        }
        if driven.fatal {
            self.stop.stop(Stop::PresentFailed);
        }
        self.sdr_fallbacks |= driven.fell_back_to_sdr;
    }

    /// The session's timer fired: an activation retry or the census comparison.
    fn on_session_timer(&mut self) {
        self.session_timer.fired();
        let now = self.runtime.now();
        match self.session.on_timer(now) {
            Some(SessionDue::RetryActivation) => {
                let colors = self.desired_colors();
                let reset = self.kms.reset(&colors);
                self.activation_ended(reset);
            }
            Some(SessionDue::CompareCensus(at_pause)) => self.compare_census(&at_pause),
            None => {}
        }
        self.arm_session_timer();
    }

    /// Logs what changed since the pause among the census kinds that a round trip leaves as
    /// they were, measured as at the pause. The metadata blobs follow the connectors' colors:
    /// they are not compared when a color written differs from the pause's (a switch the
    /// pause interrupted, or one since), which `color_changed` says.
    fn compare_census(&mut self, at_pause: &CensusSnapshot) {
        let now = self.settled_census();
        let color_changed = self
            .heads
            .iter()
            .any(|(_, h)| h.color_at_pause != *self.kms.written_on(h.connector));
        let changes: Vec<String> = changes_across_pause(at_pause, &now)
            .iter()
            .filter(|change| !(color_changed && change.key == PROPERTY_BLOB))
            .map(ToString::to_string)
            .collect();
        tracing::info!(
            n = self.session.resumes(),
            ?changes,
            color_changed,
            "census after resume"
        );
    }

    /// The census once the frames of the moment are let go of: the client buffers of the
    /// completed frames released, the renderer's caches swept of what died, and what the
    /// sweep let go of destroyed if the GPU is done with it (a retire destroys what earlier
    /// ones deferred). The pause and the comparison after the resume measure it the same way.
    fn settled_census(&mut self) -> CensusSnapshot {
        let retire = |app: &mut Self| {
            if let Err(e) = app.runtime.retire() {
                app.gpu_failed(e);
            }
        };
        retire(self);
        self.runtime.renderer_mut().sweep_caches();
        retire(self);
        self.runtime.state().census().snapshot()
    }

    /// Arms the VT round trip for the active period that starts at `now`.
    fn arm_roundtrip(&mut self, now: MonoTime) {
        let Some(roundtrip) = &mut self.roundtrip else {
            return;
        };
        let deadline = match roundtrip.on_active(now) {
            RoundtripStep::SwitchAt(at) | RoundtripStep::StopAt(at) => Some(at),
            RoundtripStep::Nothing => None,
        };
        self.arm(|app| &mut app.roundtrip_timer, deadline);
    }

    /// Arms the session's timer at what the session has due.
    fn arm_session_timer(&mut self) {
        let deadline = self.session.deadline();
        self.arm(|app| &mut app.session_timer, deadline);
    }

    /// Arms `timer` (one of the app's) at `deadline`, or disarms it; a timer that cannot be
    /// armed ends the session.
    fn arm(
        &mut self,
        timer: fn(&mut Self) -> &mut DeadlineTimer<Self>,
        deadline: Option<MonoTime>,
    ) {
        let now = self.runtime.now();
        if let Err(e) = timer(self).set(deadline, now) {
            tracing::error!(error = %e, "cannot arm a timer");
            self.stop
                .stop(Stop::Fatal(LaunchErrorKind::EventLoop(e).into()));
        }
    }

    /// Carries out a pacing decision of `head`'s clock: its diagnostics, frame callbacks,
    /// the render wish, the timer and an overdue flip. Nothing is paced once the session is
    /// stopping.
    fn apply(&mut self, head: HeadId, d: ClockActions) {
        clock_log::write(&d.diagnostics);
        if self.stop.is_stopping() {
            return;
        }
        let now = self.runtime.now();
        let predictive = self.runtime.state().predictive();
        let Some(h) = self.heads.get_mut(head) else {
            return;
        };
        let deadline_err = h.clock.take_limiter_deadline_error();
        let limiter_hold_entered = h.clock.take_limiter_hold_entered();
        let last_fresh_anchor = h.clock.last_fresh_anchor();
        let vrr_applied = h.output.presenter().vrr().applied == Some(true);

        // The render the clock asks for is planned now: the target it is planned for is the
        // next flip its answers tell (ADR-006's M5a addendum, 9).
        let next_flip = match d.render {
            Some(target) => h.starts.ask(target, now, h.clock.grid(), predictive),
            None => {
                h.starts.withdrawn();
                h.clock.next_target(now)
            }
        };
        let pace = FramePace {
            refresh: Some(refresh_interval(h.output.output())),
            next_flip: Some(next_flip),
        };
        let retry = if d.send_client_frames {
            h.callbacks
                .answer(self.runtime.state_mut(), &mut h.clock, h.id, now, pace)
        } else {
            None
        };
        h.render_target = d.render;
        h.timer = d.timer;

        let late_dropped = h.late_dropped;
        let check_limiter = limiter_hold_entered || (d.render.is_some() && h.scene_dirty);
        if (deadline_err.is_some() || check_limiter)
            && let Some((pacing, capability, _)) = self.heads.pacing_of(head)
        {
            if let Some(err_ns) = deadline_err {
                pacing
                    .controller_mut()
                    .record_deadline_error_ns(err_ns, capability, vrr_applied);
            }
            if check_limiter {
                let _ = pacing.controller_mut().evaluate_limiter(
                    now,
                    last_fresh_anchor,
                    capability,
                    vrr_applied,
                );
            }
        }
        self.arm_pacing();
        self.arm_starts();
        match d.alarm {
            // The monotonic time of the freeze before a suspend and of the resume after it
            // makes a flip queued before it late by the time its event is read: the way
            // back from the wake sees to it (O6).
            Some(FlipAlarm::Late) if self.suspend.across_a_suspend(head) => {
                tracing::info!(
                    head = head.0,
                    "flip pending across a suspend for {:?}",
                    self.heads.limits().late
                );
            }
            Some(FlipAlarm::Late) => {
                tracing::warn!(
                    head = head.0,
                    late_dropped,
                    "flip pending for {:?}",
                    self.heads.limits().late
                );
            }
            Some(FlipAlarm::Lost) => {
                tracing::error!(
                    head = head.0,
                    late_dropped,
                    "a flip did not complete within {:?}",
                    self.heads.limits().lost
                );
                self.stop.stop(Stop::PresentFailed);
            }
            None => {}
        }
        if let Some(decision) = retry {
            self.apply(head, decision);
        }
    }

    /// The GPU failed (from the idle maintenance, a completion or a present).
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

    /// Rebuilds the device a loss left pending, with a new scene for every driven head
    /// (ADR-021), at the top of an iteration, where no head's work is in progress. Returns
    /// whether every head is to be drawn again. A rebuild that fails ends the session (exit
    /// code 1).
    fn rebuild_after_loss(&mut self) -> bool {
        if !self.recovery.blocks_rendering() || self.stop.is_stopping() {
            return false;
        }
        let outputs = self.heads.iter_mut().map(|(_, h)| (h.id, &mut h.output));
        let host = OutputsRebuild::new(&mut self.runtime, &self.handle, outputs);
        #[cfg(test)]
        let host = host.with_scene_fault(self.rebuild_scene_fault);
        let mut host = host;
        let rebuilt = self.recovery.run_pending(&mut host, &mut *self.devices);
        let redraw = host.redraw_asked();
        if rebuilt.is_err() {
            self.stop
                .stop(Stop::Fatal(LaunchErrorKind::DeviceLost.into()));
            return false;
        }
        // The frames of the new device cost what nothing measured yet.
        let now = self.runtime.now();
        for (_, h) in self.heads.iter_mut() {
            h.recent.reset_timing(now);
            h.starts.change(GenerationChange::Rebuild);
        }
        self.arm_recovery_timer();
        redraw
    }

    /// The watchdog of a rebuild: it gives up (exit code 1) once no frame of the new device
    /// flipped in time, counting from the latest moment a flip could come (not while the
    /// session is paused or every head is off).
    fn on_recovery_timer(&mut self) {
        self.recovery_timer.fired();
        let now = self.runtime.now();
        if self.no_flip_can_come() {
            self.recovery.no_flip_expected(now);
        } else if self.recovery.tick(now) == Some(RecoveryStep::GiveUp) {
            self.stop
                .stop(Stop::Fatal(LaunchErrorKind::DeviceLost.into()));
            return;
        }
        self.arm_recovery_timer();
    }

    /// Whether no head can flip now: the session is paused, or every head is off.
    fn no_flip_can_come(&self) -> bool {
        !self.session.is_active() || self.heads.iter().all(|(_, h)| h.power != HeadPower::On)
    }

    /// A flip can come again (the session is active again, or a head powered on): a
    /// rebuild's watchdog counts from now.
    fn flips_can_come(&mut self) {
        if self.recovery.deadline().is_some() {
            let now = self.runtime.now();
            self.recovery.no_flip_expected(now);
            self.arm_recovery_timer();
        }
    }

    /// Arms the watchdog's timer at the recovery's deadline, or disarms it.
    fn arm_recovery_timer(&mut self) {
        let deadline = self.recovery.deadline();
        self.arm(|app| &mut app.recovery_timer, deadline);
    }

    fn follow_output_settings(&mut self) {
        for (head, h) in self.heads.iter_mut() {
            let identity = self
                .configured
                .heads()
                .iter()
                .find(|candidate| candidate.id == head)
                .map(|candidate| &candidate.identity);
            let permission = match identity {
                None => Err("unknown_output"),
                Some(id) if !self.wishes.allows_tearing(id) => Err("tearing_disabled"),
                Some(_) if !h.output.presenter().supports_async_page_flip() => {
                    Err("unsupported_device")
                }
                Some(_) => Ok(()),
            };
            h.output
                .presenter_mut()
                .prefer_async_formats(permission.is_ok());
            match permission {
                Err(reason) => h.immediate = Err(reason),
                Ok(()) if h.immediate.is_err() => h.immediate = Ok(Default::default()),
                Ok(()) => {}
            }
            let enabled = identity.is_some_and(|id| self.wishes.blue_noise(id));
            if h.output.scene_mut().set_blue_noise(enabled) {
                h.output
                    .invalidate_render_state(InvalidateReason::ColorChanged);
                self.runtime.state_mut().redraw_scene();
            }
        }
    }

    /// The end of every loop iteration: deferred requests, what the iteration asked of the
    /// backend, the redraw requests of the iteration's commits, the renders the pacing asks
    /// for, then the flush.
    fn after_iteration(&mut self) {
        let rebuilt = self.rebuild_after_loss();
        for (_, h) in self.heads.iter_mut() {
            if let Some(stats) = &mut h.stats {
                stats.woke();
            }
        }
        self.look_for_wake();
        if let Err(e) = self
            .runtime
            .process_deferred(&self.handle, |app| &mut app.runtime)
        {
            self.gpu_failed(e);
        }
        for action in self.runtime.state_mut().take_actions() {
            actions::carry_out(action, self);
        }
        if self.runtime.state_mut().take_outputs_reload() {
            self.reload_outputs();
        }
        // The heads as output-management clients see them now, then the configurations
        // they applied or tested in the dispatch (synchronous turns, as kokectl's changes:
        // m6-plan 4.13), each answer followed by the heads it changed.
        crate::app::shell::heads::served::serve(self);
        self.follow_sdr_fallbacks();
        self.follow_auto_hdr();
        self.follow_output_settings();
        self.follow_device_config();
        self.follow_keyboard_leds();
        // The decorations' loop: their configures, layouts, publications and notices
        // (`app::ui::drive`), before the deadlines and the frames.
        self.runtime.state_mut().run_decorations();
        let deadline = self.runtime.state().txn_deadline();
        self.arm(|app| &mut app.txn_timer, deadline);
        let deadline = self.runtime.state().policy_deadline();
        self.arm(|app| &mut app.policy_timer, deadline);
        let redraw = self.runtime.state_mut().take_redraw();
        let now = self.runtime.now();
        let idle = self.runtime.state_mut().follow_idle(now);
        self.arm(|app| &mut app.idle_timer, idle);
        self.carry_out_power();
        // What each head's VRR policy wants now (the iteration's changes of the windows, the
        // lock, an overview, a color switch, the power; the debounce's end).
        self.follow_vrr_policy();
        if self.runtime.state().sleep_waits() {
            let settled = self.flips_settled();
            self.runtime.settle_sleep(settled);
        }
        // A debug scene that moves is new at every iteration (each vblank wakes one).
        let moving_scene = rebuilt || self.debug.is_animated();
        // Each head counts the iteration with what its requests ask of it, as they are handed
        // out (`app::frame_counts`).
        let own = DamageCauses::default()
            .with(DamageCause::Rebuilt, rebuilt)
            .with(DamageCause::DebugScene, self.debug.is_animated());
        for (_, h) in self.heads.iter_mut() {
            let asks = IterationAsks::of(&redraw, own, h.id);
            h.counts.asked(asks);
            if asks.damage.is_empty()
                && !asks.animating
                && !asks.callbacks
                && h.render_target.is_none()
                && !h.clock.repeat_due()
                && !h.clock.has_work()
                && h.timer.is_none()
                && !h.output.presenter().flip_pending()
            {
                h.idle_wakeups = h.idle_wakeups.saturating_add(1);
            }
        }
        // The iteration's event can include damage routed only to other heads.
        let heads: Vec<(HeadId, OutputId)> =
            self.heads.iter().map(|(head, h)| (head, h.id)).collect();
        let hand_out = redraw.hand_out(heads.iter().map(|&(_, id)| id), moving_scene, now);
        if hand_out.vrr {
            for &(head, id) in &heads {
                let Some(since) = hand_out.since_of(id) else {
                    continue;
                };
                let scene_changed =
                    moving_scene || redraw.damage_of(id).is_some_and(|d| !d.only_cursor());
                if scene_changed {
                    self.content_changed(head, now);
                }
                self.pace_vrr(head);
                if let Some(h) = self.heads.get_mut(head) {
                    h.damage_since = Some(h.damage_since.map_or(since, |old| old.min(since)));
                    h.starts.damaged(!scene_changed);
                    let decision =
                        vrr_pacing::redraw(&mut h.clock, hand_out.event, scene_changed, now);
                    self.apply(head, decision);
                }
            }
        }
        for id in redraw.frame_callbacks {
            let Some(head) = self.heads.showing(id) else {
                continue;
            };
            if let Some(h) = self.heads.get_mut(head) {
                let decision = if h.scene_dirty && !redraw.independent_callbacks.contains(&id) {
                    h.clock.request_scene_callback(now)
                } else {
                    h.clock.handle(ClockEvent::FrameRequested, now)
                };
                self.apply(head, decision);
            }
        }
        // The animations' next frames (ADR-027 decision 7): the clock draws at its next
        // chance, as for damage (a paused output's clock draws nothing).
        for id in redraw.animating {
            let Some(head) = self.heads.showing(id) else {
                continue;
            };
            self.content_changed(head, now);
            if let Some(h) = self.heads.get_mut(head) {
                let decision = h.clock.handle(ClockEvent::Damage, now);
                self.apply(head, decision);
            }
        }
        self.render_due();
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
        self.arm(|app| &mut app.frame_callbacks_timer, deadline);
        self.arm_hotplug();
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
        self.arm(|app| &mut app.capture_timer, deadline);
    }

    /// The scene of `head`'s output at `now` for the frame of `target` (`Runtime::scene_at`),
    /// with the debug overlay.
    /// `None` for a head that is not driven.
    fn scene(&mut self, head: HeadId, now: MonoTime, target: MonoTime) -> Option<SceneSnapshot> {
        let h = self.heads.get(head)?;
        let id = h.id;
        let t = now.saturating_duration_since(self.started);
        let snapshot = output_scene(&mut self.runtime, &mut self.debug, id, &h.output, t, target);
        self.heads.get_mut(head)?.locked_scene = snapshot.lock.is_some();
        Some(snapshot)
    }

    /// Draws the heads whose renders the clocks ask for and whose planned starts came, the
    /// earliest target first (m5a-plan 4.7), after telling each head's starts what started
    /// on its output (an effect, a capture: a waiting frame is drawn at once); then arms the
    /// start timer at the next planned start after the look
    /// ([`arm_starts_after`](Self::arm_starts_after)).
    fn render_due(&mut self) {
        let now = self.runtime.now();
        let predictive = self.runtime.state().predictive();
        let state = self.runtime.state();
        let mut due = Vec::new();
        let mut repeat_heads = Vec::new();
        for (head, h) in self.heads.iter_mut() {
            if h.clock.repeat_due() {
                repeat_heads.push(head);
            }
            h.starts.watch(Watch {
                animating: state.output_animating(h.id),
                captured: state.capture_on_output(h.id) != PlaneCapture::None,
            });
            let Some(target) = h.render_target else {
                continue;
            };
            let predictive = predictive && h.predict_start(state, now);
            h.starts.ask(target, now, h.clock.grid(), predictive);
            if let Some(planned) = h.starts.due(now) {
                due.push((head, planned));
            }
        }
        for head in draw_order(due) {
            if self.stop.is_stopping() {
                break;
            }
            self.render(head);
        }
        for head in repeat_heads {
            if self.stop.is_stopping() {
                break;
            }
            self.render_repeat(head);
        }
        self.arm_starts_after(now);
    }

    /// Drop a missed opportunity. A repeat never gets deferred behind another KMS operation.
    fn render_repeat(&mut self, head: HeadId) {
        let now = self.runtime.now();
        let Some((pacing, capability, h)) = self.heads.pacing_of(head) else {
            return;
        };
        if !h.clock.take_repeat_due() {
            return;
        }
        pacing
            .controller_mut()
            .set_async_active(h.immediate_due(self.runtime.state(), now));
        let presenter = h.output.presenter_mut();
        let allowed = !self.recovery.blocks_rendering()
            && self.session.is_active()
            && h.power == power::HeadPower::On
            && !h.hdr.held()
            && !h.hdr.switching()
            && !h.scene_dirty
            && !h.clock.has_redraw()
            && h.render_target.is_none()
            && self.kms_order.repeat_allowed(h.crtc)
            && pacing
                .controller_mut()
                .next_repeat_deadline(
                    now,
                    capability,
                    presenter.vrr().applied == Some(true),
                    presenter.flip_pending(),
                )
                .is_some_and(|at| at <= now);
        if !allowed {
            pacing.controller_mut().on_fresh_damage();
            let decision = h.clock.handle(ClockEvent::Poll, now);
            self.apply(head, decision);
            return;
        }
        let queued = match presenter.repeat_current() {
            Ok(queued) => queued,
            Err(error) => {
                tracing::debug!(%error, connector=%h.name,"software repeat refused");
                false
            }
        };
        if queued {
            self.kms_order.flip_queued(h.crtc);
        }
        let decision = pacing.repeat_presented(&mut h.clock, queued, self.runtime.now());
        self.apply(head, decision);
    }

    /// Presents one frame of `head` if the clock asks for it, its planned start came
    /// ([`render_asked`](Self::render_asked)) and the device's order admits it now
    /// ([`present_admitted`](Self::present_admitted)); see
    /// [`render_admitted`](Self::render_admitted).
    fn render(&mut self, head: HeadId) {
        if self.render_asked(head) && self.present_admitted(head) {
            self.render_admitted(head);
        }
    }

    /// Whether `head`'s clock asks for a frame whose planned start came
    /// (`app::render_starts`), while rendering is not blocked.
    fn render_asked(&mut self, head: HeadId) -> bool {
        if self.recovery.blocks_rendering() {
            return false;
        }
        let now = self.runtime.now();
        let predictive = self.runtime.state().predictive();
        let Some(h) = self.heads.get_mut(head) else {
            return false;
        };
        let Some(clock_target) = h.render_target else {
            return false;
        };
        let predictive = predictive && h.predict_start(self.runtime.state(), now);
        h.starts.ask(clock_target, now, h.clock.grid(), predictive);
        h.starts.due(now).is_some()
    }

    /// Presents the frame of `head` that [`render_asked`](Self::render_asked) found asked
    /// for, which the device's order admitted (at once, or handed back by
    /// [`run_kms_order`](Self::run_kms_order), which runs it in the order asked once
    /// [`render_asked`](Self::render_asked) still finds it asked for: the order is not asked
    /// again, which would put it behind what came after it; cp-m5a-3-review E3-2): for the
    /// target it was planned for, through its HDR driver (which draws black if the output's
    /// color disagrees), and hands its result to the pacing.
    fn render_admitted(&mut self, head: HeadId) {
        let now = self.runtime.now();
        let Some(h) = self.heads.get_mut(head) else {
            return;
        };
        let Some(started) = h.starts.start(now) else {
            return;
        };
        h.render_target = None;
        h.drawing = Some(started.start);
        if let Some(frame) = self.drive_for(head, Some(started.target), |hdr, t| hdr.present(t)) {
            self.presented(head, frame, FrameOf::Scene);
        }
    }

    /// Whether the device's order lets `head` present now (m5a-plan 4.11): not while a
    /// configuration's turn holds the device, nor behind an operation deferred on its CRTC
    /// before (the order hands the present back after them, to
    /// [`run_kms_order`](Self::run_kms_order)). A flip pending, or the device inactive, is
    /// the presenter's to answer, as it was.
    fn present_admitted(&mut self, head: HeadId) -> bool {
        let Some(crtc) = self.heads.get(head).map(|h| h.crtc) else {
            return true;
        };
        self.kms_order.request(KmsOp::Present { crtc }) != Admission::Deferred
    }

    /// Hands the first frames of the heads adopted since to their pacing.
    fn pace_first_frames(&mut self) {
        for (head, frame) in self.heads.take_first_frames() {
            self.presented(head, frame, FrameOf::Scene);
        }
    }

    /// Hands a frame's present of `head` to its pacing and stats.
    fn presented(&mut self, head: HeadId, frame: DrivenFrame, of: FrameOf) {
        let DrivenFrame {
            t_render,
            t_submit,
            client_commit,
            result,
            epoch,
        } = frame;
        if let Some(h) = self.heads.get_mut(head) {
            h.counts.attempted(Attempt::of(&result));
            self.runtime.state_mut().aero_frame_done(
                h.id,
                h.output.scene_mut(),
                result.as_ref().err(),
            );
        }
        let now = self.runtime.now();
        // A fifo barrier the redraw latched clears at the output's next frame.
        let mut scene_submit = None;
        let mut latched = false;
        // The present failed for want of fds (`app::present_failures`).
        let mut out_of_fds = false;
        let kind = match result {
            Ok(FrameOutcome::Queued {
                frame,
                client_buffers,
                captures,
                planes,
                user_drawn,
            }) => {
                let in_flight = frame.gpu_work.and_then(|point| {
                    let in_flight = self.count_in_flight(point);
                    self.hold_until(point, client_buffers);
                    in_flight
                });
                // Captures drawn without the frame complete on the GPU's timeline too.
                if let Some(point) = captures {
                    self.hold_until(point, Vec::new());
                }
                self.stop.frame_submitted();
                let Some(h) = self.heads.get_mut(head) else {
                    return;
                };
                latched = self
                    .runtime
                    .state_mut()
                    .output_redrawn(h.id, Redraw::Submitted(frame.id));
                self.runtime
                    .state_mut()
                    .frame_scanned_out(h.id, frame.id, zero_copy(&planes));
                // What the planes took is held until a later flip; a new path leaves the scene
                // stale where they showed client buffers (m5a-plan 4.12).
                if h.planes.queued(frame.id, &planes) {
                    h.output
                        .invalidate_render_state(InvalidateReason::PlanePath);
                }
                let swapchain = h.output.presenter_mut().swapchain_format();
                h.feedback.frame(
                    h.output.output(),
                    &h.planes.judged(&planes),
                    &planes,
                    swapchain,
                );
                self.kms_order.flip_queued(h.crtc);
                // The lock shows once the flip is done (`on_vblank`), and so does the color the
                // frame was drawn in.
                h.locked_flip = h.locked_scene;
                h.flip_epoch = Some(epoch);
                let queued = h.output.presenter_mut().last_queued();
                let start = h.drawing.take();
                let line = h.planes.stats_line(&planes);
                h.cursor_path.queued(&h.name, line.cursor);
                let gpu_work = frame.gpu_work.is_some();
                // The frame's cost counts from its start, before its scene was made; a frame
                // drawn without a plan (a first frame, a switch's) from its render.
                h.starts.queued(
                    class_of(line.primary_scanout, gpu_work),
                    start.map_or(t_render, |start| start.started),
                    now,
                    gpu_work,
                );
                if queued.is_some_and(|q| q.modeset) {
                    h.recent.modeset();
                }
                h.recent
                    .submitted(frame, t_render, start, client_commit, t_submit);
                if let Some(point) = captures {
                    h.recent.captured(point, t_render);
                }
                if let Some(point) = frame.gpu_work {
                    self.runtime
                        .state_mut()
                        .effects_submitted(h.id, point, &user_drawn);
                }
                let t_damage = h.damage_since.take();
                if let Some(stats) = &mut h.stats {
                    if let Some(start) = start {
                        stats.planned(start.record);
                    }
                    stats.frame(FrameReport {
                        outcome: StatsOutcome::Submitted,
                        t_render,
                        t_commit: Some(now),
                        ack: None,
                        in_flight,
                        in_fence: queued.map(|q| q.in_fence),
                        modeset: queued.is_some_and(|q| q.modeset),
                        frame: Some(frame.id),
                        point: frame.gpu_work,
                        t_damage,
                    });
                    stats.planes(line);
                }
                if of == FrameOf::Scene && std::mem::take(&mut h.scene_dirty) {
                    scene_submit = Some(t_submit);
                    self.vrr_fresh_submitted(head, t_submit, line.primary_scanout);
                }
                PresentOutcome::Queued
            }
            Ok(outcome @ (FrameOutcome::Skipped | FrameOutcome::Captured { .. })) => {
                // Captures drawn without a frame complete on the GPU's timeline too; they
                // recorded the snapshot copies queued before them.
                if let FrameOutcome::Captured { point } = outcome {
                    self.hold_until(point, Vec::new());
                    let id = self.heads.get(head).map(|h| h.id);
                    self.runtime
                        .state_mut()
                        .effects_snapshots_recorded(point, id);
                }
                // Imports during the attempt may have staged uploads that no frame submits.
                self.runtime.flush_uploads();
                let Some(h) = self.heads.get_mut(head) else {
                    return;
                };
                h.planes.not_queued();
                h.scene_dirty = false;
                let start = h.drawing.take();
                // `debug frames` shows the captures' GPU time of a submission without a frame.
                if let FrameOutcome::Captured { point } = outcome {
                    h.recent.captured(point, t_render);
                }
                latched = self
                    .runtime
                    .state_mut()
                    .output_redrawn(h.id, Redraw::Unchanged);
                // The screen shows the same as the scene: the last flip's frame.
                if h.locked_scene {
                    self.runtime.state_mut().lock_frame_shown(h.id);
                }
                let t_damage = h.damage_since.take();
                if let Some(stats) = &mut h.stats {
                    if let Some(start) = start {
                        stats.planned(start.record);
                    }
                    stats.frame(FrameReport {
                        outcome: StatsOutcome::Skipped,
                        t_render,
                        t_commit: None,
                        ack: None,
                        in_flight: None,
                        in_fence: None,
                        modeset: false,
                        frame: None,
                        point: None,
                        t_damage,
                    });
                }
                PresentOutcome::Unchanged { ack: None }
            }
            Err(e) => {
                let connector = self.heads.get_mut(head).map(|h| {
                    h.planes.not_queued();
                    h.drawing = None;
                    h.name.clone()
                });
                out_of_fds = e.error.out_of_fds(at_fd_limit);
                match self.present_failed(e, of, out_of_fds, connector.as_deref()) {
                    Some(kind) => kind,
                    None => return,
                }
            }
        };
        let Some(h) = self.heads.get_mut(head) else {
            return;
        };
        let decision = h.clock.handle_presentation(kind, scene_submit, now);
        if kind == PresentOutcome::Failed {
            self.vrr_present_failed(head);
            self.present_failure_counted(head, out_of_fds, now);
        }
        self.apply(head, decision);
        if latched && let Some(h) = self.heads.get_mut(head) {
            let decision = h.clock.handle(ClockEvent::FrameRequested, now);
            self.apply(head, decision);
        }
        self.observe_vrr(head);
    }

    /// A failed present of `head` (`out_of_fds`: for want of fds), which its clock was told
    /// of, joins its run of failures (`app::present_failures`): the session goes on, the
    /// want of fds is told, or the session ends.
    fn present_failure_counted(&mut self, head: HeadId, out_of_fds: bool, now: MonoTime) {
        let Some(h) = self.heads.get_mut(head) else {
            return;
        };
        match h
            .failures
            .failed(out_of_fds, h.clock.consecutive_failures(), now)
        {
            Verdict::Retry {
                tell_out_of_fds: false,
            } => {}
            Verdict::Retry {
                tell_out_of_fds: true,
            } => self
                .runtime
                .state()
                .log_presents_out_of_fds(&h.name, OUT_OF_FDS_FOR),
            Verdict::StopFailing => {
                tracing::error!(
                    failures = h.clock.consecutive_failures(),
                    connector = %h.name,
                    "presenting keeps failing"
                );
                self.stop.stop(Stop::PresentFailed);
            }
            Verdict::StopOutOfFds => {
                tracing::error!(
                    failures = h.clock.consecutive_failures(),
                    connector = %h.name,
                    for_s = OUT_OF_FDS_FOR.as_secs(),
                    "presenting has failed for want of open files"
                );
                self.stop.stop(Stop::PresentFailed);
            }
        }
    }

    /// For the stats: the frames in flight once a frame is submitted as `point`.
    fn count_in_flight(&mut self, point: GpuPoint) -> Option<u32> {
        if !self.heads.has_stats() {
            return None;
        }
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

    /// What a failed present of a frame `of` (for want of fds if `out_of_fds`:
    /// `PresentError::out_of_fds`) on the head of `connector` (for the log) means for the
    /// pacing; `None` if the session ends. The frame's client buffers stay alive until the GPU
    /// is done when it may have been submitted (CT-6).
    fn present_failed(
        &mut self,
        e: FrameError,
        of: FrameOf,
        out_of_fds: bool,
        connector: Option<&str>,
    ) -> Option<PresentOutcome> {
        if let Some(point) = e.hold_point(self.runtime.last_submitted()) {
            self.hold_until(point, e.client_buffers);
            if self.stop.is_stopping() {
                return None;
            }
        }
        match e.error {
            // One flip is pending at most, so a free buffer is always left.
            PresentError::SwapchainExhausted => {
                tracing::error!("no scanout buffer is free");
                self.stop.stop(Stop::PresentFailed);
                None
            }
            // The presenter logged why.
            PresentError::NonExportableRenderFence => {
                self.stop.stop(Stop::PresentFailed);
                None
            }
            error @ PresentError::Kms(_) if refused_for_session(&error) => {
                tracing::info!(%error, "KMS refused a frame while the session goes away");
                Some(PresentOutcome::Failed)
            }
            // The HDR driver answers the refusal (a retry, a rollback, the switch abandoned)
            // and logged it.
            error @ PresentError::Kms(_) if of == FrameOf::Switch => {
                tracing::debug!(%error, "KMS refused a frame of the color switch");
                Some(PresentOutcome::Failed)
            }
            // One WARN for a run of failures for want of fds (`presented`), the rest at DEBUG.
            error @ PresentError::Kms(_) if out_of_fds => {
                tracing::debug!(%error, "KMS refused a frame for want of fds; retrying");
                Some(PresentOutcome::Failed)
            }
            error @ PresentError::Kms(_) => {
                tracing::warn!(%error, "KMS refused a frame; retrying");
                Some(PresentOutcome::Failed)
            }
            error @ PresentError::Render(_) => {
                if let Err(e) = self.runtime.retire() {
                    self.gpu_failed(e);
                    if self.stop.is_stopping() {
                        return None;
                    }
                }
                // One WARN for a run of failures for want of fds (`presented`), the rest at
                // DEBUG (H1-7).
                if out_of_fds {
                    tracing::debug!(
                        connector,
                        error = %error.with_causes(),
                        "presenting a frame failed for want of fds; retrying"
                    );
                } else {
                    tracing::warn!(connector, error = %error.with_causes(), "{RENDER_FAILED}");
                    tracing::warn!(%error, "presenting a frame failed; retrying");
                }
                Some(PresentOutcome::Failed)
            }
            error @ (PresentError::Host(_)
            | PresentError::Undelivered { .. }
            | PresentError::Allocate(_)) => {
                tracing::error!(%error, "a present failed in a way the TTY does not know");
                self.stop.stop(Stop::PresentFailed);
                None
            }
        }
    }

    /// When a flip happened: the vblank's monotonic timestamp, or `now` with a realtime one
    /// (warned about once) or without a time (told once).
    fn flip_time(&mut self, time: VblankTime, now: MonoTime) -> MonoTime {
        match time {
            VblankTime::Monotonic(t) => t,
            VblankTime::Realtime => {
                if !self.realtime_vblanks {
                    self.realtime_vblanks = true;
                    tracing::warn!("vblank timestamps are not monotonic");
                }
                now
            }
            VblankTime::None => {
                if !self.vblanks_without_time {
                    self.vblanks_without_time = true;
                    tracing::info!("a vblank without a timestamp; it is timed by now");
                }
                now
            }
        }
    }

    /// Runs the started session until it stops, and ends it through [`exit`](Self::exit):
    /// inserts the stop's event sources, then the display target's (`target_sources`: the
    /// seat's, libinput's and the DRM device's), listens, and serves. A step that fails ends
    /// the session with its error (exit code 1) through the exit as well, which pauses the
    /// device. Once the signal source is registered, the exit's dispatch handles a signal
    /// that came before; if its registration fails, the drop of the source the loop gives
    /// back logs it (W11#9).
    fn run_session(
        mut self,
        event_loop: &mut EventLoop<'static, Self>,
        cfg: &LaunchConfig,
        signals: SessionSignals,
        target_sources: impl FnOnce(&LoopHandle<'static, Self>) -> Result<(), LaunchError>,
    ) -> Result<ExitStatus, LaunchError> {
        let handle = self.handle.clone();
        let served = SessionStop::insert_sources(
            &handle,
            signals,
            cfg.exit_after,
            |app| &mut app.stop,
            |app| app.runtime.reap_clients(),
        )
        .and_then(|()| target_sources(&handle))
        .and_then(|()| {
            self.runtime
                .listen(&handle, cfg.socket.as_deref(), |app| &mut app.runtime)
        })
        .and_then(|socket| {
            tracing::info!(socket, "listening");
            self.runtime.open_x_display(&cfg.x_sockets);
            self.runtime.import_environment(&socket, SessionKind::Own);
            self.serve(event_loop, &cfg.run, &socket)
        });
        if let Err(e) = served {
            tracing::error!(%e, "the session failed");
            self.stop.stop(Stop::Fatal(e));
        }
        self.exit(event_loop, cfg.census_check, cfg.validation)
    }

    /// Serves until the loop stops: announces the socket, starts the `--run` clients and the
    /// services, takes care of what the start left (the heads' first frames are queued
    /// already) before the loop waits for anything, and runs the loop.
    fn serve(
        &mut self,
        event_loop: &mut EventLoop<'static, Self>,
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
            SessionKind::Own,
        );
        self.after_iteration();
        event_loop
            .run(None, self, Self::after_iteration)
            .map_err(LaunchErrorKind::EventLoop)?;
        Ok(())
    }

    /// Ends the session, however it stopped, through [`Runtime::exit`] (with one more
    /// dispatch of `event_loop`, and the heads and the KMS device dropped with the rest of
    /// the app), and reports the exit checks. A fatal error is returned once all that is
    /// done.
    fn exit(
        mut self,
        event_loop: &mut EventLoop<'static, Self>,
        census_check: bool,
        validation: ValidationMode,
    ) -> Result<ExitStatus, LaunchError> {
        for (_, h) in self.heads.iter_mut() {
            if let Some(stats) = &mut h.stats {
                stats.flush();
            }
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
                let TtyApp {
                    runtime,
                    heads,
                    mut kms,
                    ..
                } = app;
                drop(heads);
                tracing::debug!("the outputs are off; letting the KMS device go");
                kms.release();
                runtime
            },
        );
        SessionStop::conclude(stop, &checks, census_check, validation)
    }
}

impl<C: ScanoutChain, K: KmsSession + ConnectorColors, V: VtSwitch> AppData for TtyApp<C, K, V> {
    fn state_mut(&mut self) -> &mut State {
        self.runtime.state_mut()
    }
}

/// Runs the TTY mode with the signal source created first by `app::run`. Once the mode has
/// started, every way out goes through the exit sequence; before, a failure lets the KMS
/// device go as it drops it.
pub(crate) fn run(cfg: LaunchConfig, signals: SessionSignals) -> Result<ExitStatus, LaunchError> {
    let BackendConfig::Tty { check, .. } = cfg.backend else {
        unreachable!("app::run starts the TTY mode for --backend tty only");
    };
    let (seat, seat_events, waited) =
        open_seat(&super::clock::MonotonicClock).map_err(LaunchErrorKind::Tty)?;
    tracing::info!(seat = %seat.seat(), waited_ms = waited.as_millis(), "seat active");
    if check {
        // The DRM events hold the device: as a local, they are dropped after the check.
        let (parts, _drm_events) = open_check(&cfg, seat)?;
        return check_scanout(&cfg, parts, signals);
    }
    let input_session = seat.clone();
    // The DRM events hold the device: as a local, or as a source removed after the exit,
    // they are dropped before the seat's events, which close the seat.
    let (parts, drm_events, watch) = open_heads(&cfg, seat)?;
    // libinput's events hold the input devices, opened through the seat: like the DRM
    // events, they go before the seat's.
    let (libinput, libinput_events) =
        LibinputSeat::open(&input_session).map_err(LaunchErrorKind::Tty)?;
    tracing::info!("libinput on the seat");

    let mut event_loop: EventLoop<'static, KmsApp> =
        EventLoop::try_new().map_err(LaunchErrorKind::EventLoop)?;
    let handle = event_loop.handle();
    let mut app = TtyApp::start(&cfg, parts, handle.clone(), event_loop.get_signal())?;
    app.attach_libinput(libinput);
    let (mut drm, mut seat, mut input, mut udev) = (None, None, None, None);
    // The seat's events first: once in the loop, they close the seat only after the exit,
    // also when the DRM or input events cannot be added.
    let status = app.run_session(&mut event_loop, &cfg, signals, |handle| {
        seat = Some(
            handle
                .insert_source(seat_events, |event, _, app: &mut KmsApp| {
                    app.on_session(event)
                })
                .map_err(|e| LaunchErrorKind::EventLoop(e.error))?,
        );
        input = Some(
            handle
                .insert_source(libinput_events, |event, _, app: &mut KmsApp| {
                    app.on_libinput(event)
                })
                .map_err(|e| LaunchErrorKind::EventLoop(e.error))?,
        );
        drm = Some(
            handle
                .insert_source(
                    drm_events,
                    move |event, meta, app: &mut KmsApp| match event {
                        DrmEvent::VBlank(crtc) => app.on_vblank(u32::from(crtc), *meta),
                        DrmEvent::Error(e) => app.on_drm_error(e),
                    },
                )
                .map_err(|e| LaunchErrorKind::EventLoop(e.error))?,
        );
        if let Some(watch) = watch {
            udev = Some(
                handle
                    .insert_source(watch, |ConnectorsChanged, _, app: &mut KmsApp| {
                        app.on_connectors_changed();
                    })
                    .map_err(|e| LaunchErrorKind::EventLoop(e.error))?,
            );
        }
        Ok(())
    });
    // The DRM and input events first: they hold the devices, and the seat's close the seat.
    for token in [udev, input, drm, seat].into_iter().flatten() {
        handle.remove(token);
    }
    status
}

/// Whether kokeWM's open fds are at its limit now (judgment-log 135.7): asked of a failed
/// present whose errno does not tell whether it failed for want of fds.
fn at_fd_limit() -> bool {
    FdSample::of_self().is_some_and(FdSample::at_the_limit)
}

/// Start-up steps 2 to 7 of a session: the renderer on the first render node; the KMS
/// device of its GPU's primary node, opened through `seat` with every output off; and each
/// connector's facts with its EDID's (logged). Returns the parts of the TTY mode, whose
/// chains are made on the device with the renderer's formats and whose connectors are read
/// again on a hotplug (a connector that shows another monitor than it did is probed for
/// its modes, `KnownMonitors`), the DRM events of the device, and its udev events (none,
/// with a WARN, when udev cannot be listened to: the heads then stay as they are).
fn open_heads(
    cfg: &LaunchConfig,
    mut seat: LibSeatSession,
) -> Result<(KmsParts, DrmDeviceNotifier, Option<ConnectorWatch>), LaunchError> {
    let tty = |e: TtyError| LaunchError::from(LaunchErrorKind::Tty(e));
    let census = Census::default();
    let (devices, vk, primary) = open_renderer(&census, cfg)?;
    let primary = primary.ok_or_else(|| tty(TtyError::NoDisplayGpu))?;
    let path = node_path(primary).map_err(tty)?;
    let (kms, drm_events) =
        KmsDevice::open(&mut seat, &path, StartState::AllOff, &census).map_err(tty)?;
    let kms = ReleasedOnDrop::new(kms);
    tracing::info!(path = %path.display(), start = "all_off", "kms opened");
    let watch = ConnectorWatch::open(&seat.seat(), primary.as_dev())
        .map_err(|e| tracing::warn!(%e, "udev cannot be listened to; the heads stay as they are"))
        .ok();
    let heads = read_heads(&kms, kms.connectors());
    let mut monitors = KnownMonitors::new(&heads);
    let scan: HeadScanner<KmsDevice> = Box::new(move |kms: &mut KmsDevice| {
        let read = read_heads(kms, &kms.connectors_now()?);
        monitors.refreshed(read, kms.is_master(), |head| {
            Ok(read_head(kms, &kms.probed_connector(head.connector.id)?))
        })
    });
    let render_formats = vk.render_formats();
    let render_node = scanout_node(vk.main_device());
    let scanout_planes = ScanoutPlanes::on(primary.as_dev());
    let chains: ChainMaker<KmsDevice, KmsScanout> = Box::new(DeviceChains::new(
        render_formats,
        render_node,
        scanout_planes.clone(),
    ));
    let parts = TtyParts {
        vk,
        devices: Box::new(devices),
        census,
        heads,
        chains,
        kms,
        vt: seat,
        limits: FLIP_LIMITS,
        hotplug: HotplugParts::new(scan),
        sleep: Box::new(super::clock::BootClock),
        scanout_planes,
    };
    Ok((parts, drm_events, watch))
}

/// The heads of `connectors` of `kms`: each with its EDID's facts (logged).
fn read_heads(kms: &KmsDevice, connectors: &[ConnectorFacts]) -> Vec<HeadFacts> {
    connectors.iter().map(|c| read_head(kms, c)).collect()
}

/// The head of the connector `c` of `kms`, with its EDID's facts (logged).
fn read_head(kms: &KmsDevice, c: &ConnectorFacts) -> HeadFacts {
    log_connector(c);
    let edid = c.connected.then(|| edid_or_none(kms.edid(c.id))).flatten();
    let vrr_capable = if c.connected {
        kms.vrr_capable(c.id).unwrap_or_else(|e| {
            tracing::warn!(name = %c.name, %e, "vrr_capable cannot be read; no VRR");
            None
        })
    } else {
        None
    };
    let facts = HeadFacts::read(c.clone(), edid.as_deref()).with_vrr_capable(vrr_capable);
    if c.connected {
        let identity = &facts.identity;
        match &facts.sink {
            Some(sink) => tracing::info!(
                name = %c.name,
                make = %identity.make,
                model = %identity.model,
                %sink,
                takes_pq = sink.takes_pq(),
                "head"
            ),
            None => tracing::info!(
                name = %c.name,
                make = %identity.make,
                model = %identity.model,
                "head; the sink states no HDR static metadata"
            ),
        }
    }
    facts
}

/// The node of the client dmabufs a scanout chain may scan out: the renderer's, which
/// `linux-dmabuf` advertises as its main device (`advertise_dmabuf`); none, and no client
/// buffer scanned out, if it is no DRM node.
fn scanout_node(main_device: u64) -> Option<DrmNode> {
    DrmNode::from_dev_id(main_device)
        .map_err(|e| tracing::warn!(%e, "the renderer's node is no DRM node"))
        .ok()
}

/// `--tty-check`'s start-up: the renderer, the KMS device opened through `seat` with
/// nothing changed, the output to check (`--connector`, or the first connected one, on the
/// CRTC its connector was on), its surface, and kokeWM's `Output` in the chosen mode.
/// Returns what the check takes and the DRM events of the device.
fn open_check(
    cfg: &LaunchConfig,
    mut seat: LibSeatSession,
) -> Result<(CheckParts<KmsScanout, KmsDevice>, DrmDeviceNotifier), LaunchError> {
    let BackendConfig::Tty {
        ref connector,
        scale,
        ..
    } = cfg.backend
    else {
        unreachable!("app::run starts the TTY mode for --backend tty only");
    };
    let tty = |e: TtyError| LaunchError::from(LaunchErrorKind::Tty(e));
    let census = Census::default();
    let (_, vk, primary) = open_renderer(&census, cfg)?;
    let primary = primary.ok_or_else(|| tty(TtyError::NoDisplayGpu))?;
    let path = node_path(primary).map_err(tty)?;
    let (kms, drm_events) =
        KmsDevice::open(&mut seat, &path, StartState::Unchanged, &census).map_err(tty)?;
    let mut kms = ReleasedOnDrop::new(kms);
    tracing::info!(path = %path.display(), start = "unchanged", "kms opened");
    let choice = choose_logged(&kms, connector.as_deref()).map_err(tty)?;
    let all: Vec<HeadFacts> = kms
        .connectors()
        .iter()
        .map(|c| {
            let edid = c.connected.then(|| edid_or_none(kms.edid(c.id))).flatten();
            HeadFacts::read(c.clone(), edid.as_deref())
        })
        .collect();
    start::log_identities(&all, cfg.dirs.config.as_deref());
    let (surface, mode) = kms.create_surface(&choice).map_err(tty)?;
    let facts = all
        .into_iter()
        .find(|f| f.connector.id == choice.connector)
        .ok_or_else(|| {
            tty(TtyError::Query(io::Error::other(
                "the chosen connector is gone",
            )))
        })?;
    let output = heads::tty_output(&facts, head_mode(mode));
    let frame = output_frame(mode, scale.unwrap_or(Scale120::ONE));
    let (gbm, render_formats, cursor_size) =
        (kms.gbm().clone(), vk.render_formats(), kms.cursor_size());
    let render_node = scanout_node(vk.main_device());
    let chain: ChainBuilder<KmsScanout> = Box::new(move |output| {
        let scanout = KmsScanout::new(
            output,
            surface,
            &gbm,
            render_formats,
            cursor_size,
            render_node,
        )?;
        let (fourcc, modifiers) = scanout.format();
        let modifiers: Vec<String> = modifiers
            .iter()
            .map(|&m| format!("{:#x}", u64::from(m)))
            .collect();
        tracing::info!(%fourcc, ?modifiers, "scanout chain");
        Ok(scanout)
    });
    let parts = CheckParts {
        vk,
        census,
        output,
        frame,
        chain,
        kms,
    };
    Ok((parts, drm_events))
}

/// The WARN of an EDID that cannot be read: it is taken as none.
const EDID_UNREAD: &str = "the EDID cannot be read; taking the sink as one without an EDID";

/// The EDID KMS reports, or none (with a WARN) when it cannot be read.
fn edid_or_none(edid: Result<Option<Vec<u8>>, TtyError>) -> Option<Vec<u8>> {
    edid.unwrap_or_else(|e| {
        tracing::warn!(%e, "{EDID_UNREAD}");
        None
    })
}

/// The debug HDR pattern's target: the output's HDR choice, or plan 3's defaults without
/// one.
fn pattern_color(colors: &ColorSchedule) -> PatternColor {
    match colors.hdr().map(|hdr| *hdr.color()) {
        Some(OutputColor::Hdr10 {
            reference_white,
            display,
        }) => PatternColor {
            reference_white,
            display,
        },
        _ => PatternColor::nominal(),
    }
}

/// The factory of the renderers on the GPU of the first render node (counted in `census`,
/// with `--validation`), its first renderer, and that GPU's primary (display) node if it has
/// one.
fn open_renderer(
    census: &Census,
    cfg: &LaunchConfig,
) -> Result<(VkRenderDeviceFactory, VkRenderer, Option<DrmNodeId>), LaunchError> {
    let io_error = |e| LaunchError::from(LaunchErrorKind::Io(e));
    let names = std::fs::read_dir(DRI_DIR)
        .map_err(io_error)?
        .filter_map(|entry| entry.ok().map(|entry| entry.file_name()));
    let first = render_nodes(names)
        .into_iter()
        .next()
        .ok_or(LaunchErrorKind::Tty(TtyError::NoDisplayGpu))?;
    let node = DrmNodeId::from_path(&Path::new(DRI_DIR).join(first)).map_err(io_error)?;
    let mut devices = VkRenderDeviceFactory::new(node, census, cfg);
    let vk = devices.open_first()?;
    let info = vk.gpu().info();
    tracing::info!(render = ?info.render_node, primary = ?info.primary_node, "gpu");
    let primary = info.primary_node;
    Ok((devices, vk, primary))
}

/// The output to drive among the connectors of `kms` (`wanted`, or the first connected),
/// logged with the facts it was chosen from and whether KMS takes IN_FENCE for it.
fn choose_logged(kms: &KmsDevice, wanted: Option<&str>) -> Result<OutputChoice, TtyError> {
    let connectors = kms.connectors();
    connectors.iter().for_each(log_connector);
    let choice = choose_output(connectors, wanted)?;
    let mode = connectors
        .iter()
        .find(|c| c.id == choice.connector)
        .and_then(|c| c.modes.get(choice.mode))
        .map(|m| format!("{}x{}@{}", m.width, m.height, m.refresh_mhz));
    tracing::info!(
        name = %choice.name,
        mode = mode.as_deref().unwrap_or("?"),
        crtc = choice.crtc,
        crtc_was_current = choice.crtc_was_current,
        left_off = ?choice.left_off,
        "output chosen"
    );
    tracing::info!(supported = kms.fencing_supported(&choice)?, "fencing");
    Ok(choice)
}

/// The scene of output `id` `t` into the session, for the frame of `target`: its windows
/// (or the session lock), the pointer's cursor, and the debug scene; its glasses drawn with
/// the table `glasses` (its output's render state) tells.
fn output_scene(
    runtime: &mut Runtime,
    debug: &mut DebugScene,
    id: OutputId,
    glasses: &(impl OutputGlasses + ?Sized),
    t: Duration,
    target: MonoTime,
) -> SceneSnapshot {
    let mut snapshot = runtime.scene_at(id, target, glasses);
    if let Some(frame) = runtime.state().output_frame(id) {
        debug.add_to(&mut snapshot, &frame, t);
    }
    snapshot
}

/// Logs `connector`'s facts.
fn log_connector(c: &ConnectorFacts) {
    let modes: Vec<String> = c
        .modes
        .iter()
        .map(|m| format!("{}x{}@{}", m.width, m.height, m.refresh_mhz))
        .collect();
    tracing::info!(
        name = %c.name,
        id = c.id,
        connected = c.connected,
        current_crtc = ?c.current_crtc,
        ?modes,
        "connector"
    );
}

/// The TTY backend switches the VT through its seat, sets its heads' modes through the
/// configurator (`outputs`; m2-plan 3.22), each head's power (`power`; 3.26) and color
/// through its HDR driver, and exits.
impl<C: ScanoutChain + 'static, K: KmsSession + ConnectorColors + 'static, V: VtSwitch + 'static>
    BackendControl for TtyApp<C, K, V>
{
    fn switch_vt(&mut self, vt: u32) -> Result<(), ControlError> {
        self.vt
            .switch_vt(vt)
            .map_err(|e| ControlError::Refused(Box::new(e)))
    }

    /// Checks `kms` against the heads, or carries it out after the TEST of the whole device
    /// (`arbitration`); a configuration KMS refuses as a whole is answered with the refusal
    /// and changes nothing (m5a-plan 3 の 22).
    fn configure_outputs(
        &mut self,
        mode: ConfigureMode,
        kms: &[KmsStep],
    ) -> Result<(), ControlError> {
        let desired = self.desired.clone();
        let vrr = vrr::VrrAsks::default();
        self.configure_outputs_with(mode, kms, &desired, &vrr, OnRefusedTest::Refuse)
    }

    /// Powers `head` on or off (`power`); refused for a head that is not driven.
    fn set_power(&mut self, head: HeadId, power: Power) -> Result<(), ControlError> {
        self.set_head_power(head, power)
    }

    /// Asks `head`'s HDR driver for `color` (a switch); refused for a head that is not
    /// driven, one that is powered off, a color its sink cannot show, and the color KMS
    /// refused when the head was made in its mode just before (m2-plan 3.24: it shows its
    /// new mode in SDR).
    fn set_color(&mut self, head: HeadId, color: DesiredColor) -> Result<(), ControlError> {
        if self.heads.get(head).is_some() && !self.head_on(head) {
            return Err(ControlError::Refused(
                "the head is powered off; it takes a color once it is on".into(),
            ));
        }
        if let Some(refused) = self
            .heads
            .get_mut(head)
            .and_then(|h| h.take_refused_color(color))
        {
            return Err(ControlError::Refused(Box::new(refused)));
        }
        let driven = self
            .drive(head, |hdr, t| hdr.ask(color, t))
            .ok_or(ConfigureError::UnknownHead(head))?
            .map_err(|e| ControlError::Refused(Box::new(e)))?;
        self.carry_out(head, Some(driven));
        Ok(())
    }

    fn request_exit(&mut self) {
        self.stop.stop(Stop::Requested);
    }
}

impl<C: ScanoutChain + 'static, K: KmsSession + ConnectorColors + 'static, V: VtSwitch + 'static>
    Launcher for TtyApp<C, K, V>
{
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

/// `mode` as the configuration names it: its size and refresh.
fn head_mode(mode: DrmMode) -> crate::output::configure::Mode {
    let (w, h) = mode.size();
    crate::output::configure::Mode {
        size: Size::new(i32::from(w), i32::from(h)).expect("a mode's size is not negative"),
        refresh_mhz: ModeFacts::from(mode).refresh_mhz,
    }
}

/// The frame of kokeWM's output in `mode` at `scale`: at the global origin, untransformed.
fn output_frame(mode: DrmMode, scale: Scale120) -> OutputFrame {
    let (w, h) = mode.size();
    let size = Size::new(i32::from(w), i32::from(h)).expect("a mode's size is not negative");
    OutputFrame::new(Point::new(0, 0), size, scale, Transform::Normal)
        .expect("a mode of at most 65535 pixels a side at any scale makes an output frame")
}

/// The refresh interval of `output`'s mode, or 60 Hz's for a mode without a refresh.
fn refresh_interval(output: &Output) -> Duration {
    output
        .current_mode()
        .and_then(|mode| u64::try_from(mode.refresh).ok())
        .filter(|&millihertz| millihertz > 0)
        .map_or(DEFAULT_REFRESH_INTERVAL, |millihertz| {
            Duration::from_nanos(1_000_000_000_000 / millihertz)
        })
}

/// `--tty-check`: builds the output's scanout chain (a TEST_ONLY commit) and draws one black
/// frame into it without queueing it, then ends through the exit checks. The device is
/// paused before anything that holds its surface is dropped, so nothing commits on the way
/// out and the screen never changes, also when a step fails. A failed TEST_ONLY commit is
/// the exception: Smithay drops the surface inside `DrmCompositor::new` while the device is
/// active, which turns its CRTC off until the seat closes (logind and fbcon restore the
/// console).
///
/// `signals` have been blocked since the start: the exit's dispatch handles those that
/// came as a session does. A step that fails before `signals` joins the loop drops it,
/// which logs a stop signal still pending and keeps them blocked.
fn check_scanout<C: ScanoutChain + 'static, K: KmsSession + ConnectorColors>(
    cfg: &LaunchConfig,
    parts: CheckParts<C, K>,
    signals: SessionSignals,
) -> Result<ExitStatus, LaunchError> {
    let CheckParts {
        vk,
        census,
        output,
        frame,
        chain,
        kms,
    } = parts;
    // Declared after `chain`, which holds the surface, so dropped (letting go) before it.
    let mut kms = kms;
    let display = Display::<State>::new().map_err(|e| LaunchErrorKind::Io(io::Error::other(e)))?;
    let state = State::new(&display.handle(), census.clone());
    let mut runtime = Runtime::new(display, state, vk, census);
    let mut scene = runtime
        .renderer_mut()
        .create_output_scene(frame.mode_size())
        .map_err(LaunchErrorKind::Renderer)?;
    show_frame(&output, &frame);
    let mut scanout = chain(&output).map_err(LaunchErrorKind::Scanout)?;
    let nothing: [SolidColorRenderElement; 0] = [];
    let drawn = scanout.draw(
        &mut runtime.renderer_mut().view(&mut scene),
        &nothing,
        PlaneFlags::COMPOSITE,
    );
    kms.pause();

    let mut event_loop: EventLoop<'static, ScanoutCheck<C>> =
        EventLoop::try_new().map_err(LaunchErrorKind::EventLoop)?;
    let handle = event_loop.handle();
    SessionStop::insert_sources(
        &handle,
        signals,
        None,
        |check| &mut check.stop,
        |check| check.runtime.reap_clients(),
    )?;
    let mut stop = SessionStop::new(cfg, event_loop.get_signal());
    if let Err(e) = drawn {
        stop.stop(Stop::Fatal(LaunchErrorKind::Scanout(e).into()));
    }
    let mut reason = None;
    let checks = Runtime::exit(
        ScanoutCheck {
            runtime,
            stop,
            _scanout: scanout,
            _scene: scene,
        },
        |check| &mut check.runtime,
        &handle,
        |check| {
            if let Err(e) = event_loop.dispatch(Some(Duration::ZERO), check) {
                tracing::warn!(%e, "the dispatch after closing the clients failed");
            }
        },
        |check| {
            reason = check.stop.into_reason();
            check.runtime
        },
    );
    SessionStop::conclude(reason, &checks, cfg.census_check, cfg.validation)
}

/// What `--tty-check` drew with: the loop data of its exit, which drops the chain and the
/// scene before the exit checks of the outputs.
struct ScanoutCheck<C> {
    runtime: Runtime,
    /// A failed draw, or a signal.
    stop: SessionStop,
    _scanout: C,
    _scene: OutputScene,
}

/// The KMS device of the TTY mode, from its opening to the end of the mode, let go when
/// dropped: unless it is paused, the SDR default is put back on each connector with another
/// color state written, then it is paused. A normal exit, a signal, a failed start, a
/// fatal error and a panic's unwinding all take this one way; a SIGKILL does not. A drop
/// pauses the device also after a [`release`](Self::release) that panicked.
///
/// Smithay must not drop the device while it is active: it would commit the whole KMS state
/// it recorded at the opening, immutable properties included, which the kernel always
/// refuses (an ERROR in the log). Paused, the device commits nothing more, and the console
/// comes back when the seat closes (logind and fbcon). The device's other holders (the
/// output's surface, the DRM events) may be dropped before or after it.
pub(crate) struct ReleasedOnDrop<K: KmsSession + ConnectorColors> {
    kms: K,
    /// Paused, and neither activated nor reset since.
    paused: bool,
    /// [`release`](Self::release) is done.
    released: bool,
}

impl<K: KmsSession + ConnectorColors> ReleasedOnDrop<K> {
    /// Holds `kms`, which is in use.
    pub(crate) fn new(kms: K) -> Self {
        Self {
            kms,
            paused: false,
            released: false,
        }
    }

    /// Lets the device go, once: puts the SDR default back on each connector with another
    /// color state written while the session is there (the outcome is logged per connector:
    /// `color restore ok`, or `color restore skipped: session paused` without writing), then
    /// pauses the device.
    pub(crate) fn release(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        for connector in self.kms.colored() {
            match self.kms.on(connector).restore_default() {
                Restored::Written(read_back) => {
                    tracing::info!(connector, ?read_back, "color restore ok");
                }
                Restored::AlreadyDefault => {}
                Restored::SessionLost => {
                    tracing::info!(connector, "color restore skipped: session paused");
                }
                Restored::Failed(e) => tracing::error!(connector, %e, "color restore failed"),
            }
        }
        self.pause();
    }
}

impl<K: KmsSession + ConnectorColors> KmsSession for ReleasedOnDrop<K> {
    /// Pauses the device unless it is paused already.
    fn pause(&mut self) {
        if !self.paused {
            self.paused = true;
            self.kms.pause();
        }
    }

    /// An activation may leave the device active also when it fails.
    fn activate(&mut self, colors: &[(u32, ConnectorColorState)]) -> Result<(), TtyError> {
        self.paused = false;
        self.kms.activate(colors)
    }

    /// A reset may leave the device active also when it fails.
    fn reset(&mut self, colors: &[(u32, ConnectorColorState)]) -> Result<(), TtyError> {
        self.paused = false;
        self.kms.reset(colors)
    }

    fn head_state(&self, connector: u32, crtc: u32) -> Result<HeadState, TtyError> {
        self.kms.head_state(connector, crtc)
    }
}

impl<K: KmsSession + ConnectorColors> Deref for ReleasedOnDrop<K> {
    type Target = K;

    fn deref(&self) -> &K {
        &self.kms
    }
}

impl<K: KmsSession + ConnectorColors> DerefMut for ReleasedOnDrop<K> {
    fn deref_mut(&mut self) -> &mut K {
        &mut self.kms
    }
}

impl<K: KmsSession + ConnectorColors> Drop for ReleasedOnDrop<K> {
    fn drop(&mut self) {
        self.release();
        self.pause();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::rc::Rc;

    use koke_resource::census::Census;
    use smithay::reexports::rustix::io::Errno;
    use tracing::Level;

    use super::ReleasedOnDrop;
    use crate::assert_census_eq;
    use crate::backend::tty::color::writer::CommitMode;
    use crate::backend::tty::color::{
        Colorspace, ConnectorColor as _, ConnectorColorState, HdrStaticMetadata,
    };
    use crate::backend::tty::kms::KmsSession as _;
    use crate::testkit::fake_color_kms::{FakeColorKms, dp2};
    use crate::testkit::fake_tty::FakeKms;
    use crate::testkit::log_capture::{CapturedLog, LoggedEvent, capture};
    use crate::testkit::tty_journal::{DeviceState, TtyEntry, TtyJournal};

    const SDR: ConnectorColorState = ConnectorColorState::SDR;

    /// HDR on DP-2 with its EDID's luminance.
    fn hdr() -> ConnectorColorState {
        ConnectorColorState {
            colorspace: Colorspace::Bt2020Rgb,
            hdr_metadata: Some(HdrStaticMetadata::bt2020_pq(1107.1, 972.2, 0.1064)),
            max_bpc: 10,
        }
    }

    fn device(journal: &TtyJournal) -> ReleasedOnDrop<FakeKms> {
        device_counted(journal, &Census::default())
    }

    fn device_counted(journal: &TtyJournal, census: &Census) -> ReleasedOnDrop<FakeKms> {
        ReleasedOnDrop::new(FakeKms::new(journal.clone(), DeviceState::new(), census))
    }

    /// DP-2's Colorspace and max bpc, and whether HDR_OUTPUT_METADATA names a blob.
    fn shown(color: &Rc<RefCell<FakeColorKms>>) -> (Option<u64>, bool, Option<u64>) {
        let color = color.borrow();
        (
            color.value(dp2::CONNECTOR, dp2::COLORSPACE),
            color
                .value(dp2::CONNECTOR, dp2::HDR_OUTPUT_METADATA)
                .is_some_and(|blob| blob != 0),
            color.value(dp2::CONNECTOR, dp2::MAX_BPC),
        )
    }

    const SHOWS_SDR: (Option<u64>, bool, Option<u64>) = (Some(0), false, Some(8));

    /// The one line logged with `message`.
    fn one_line<'a>(log: &'a CapturedLog, message: &str) -> &'a LoggedEvent {
        let lines = log.lines(message);
        assert_eq!(lines.len(), 1, "{message:?} in {log:?}");
        lines[0]
    }

    /// The device is paused once: when it is dropped, unless it is paused already; an
    /// activation or a reset, which may leave it active even when it fails, makes the next
    /// pause or the drop pause it again.
    #[test]
    fn the_device_is_paused_once_when_dropped_or_asked() {
        let journal = TtyJournal::new();

        drop(device(&journal));
        assert_eq!(journal.take(), [TtyEntry::KmsPause], "paused when dropped");

        let mut kms = device(&journal);
        kms.pause();
        kms.pause();
        drop(kms);
        assert_eq!(journal.take(), [TtyEntry::KmsPause], "not paused again");

        let mut kms = device(&journal);
        kms.pause();
        kms.fail_next_activations(1);
        assert!(kms.activate(&[(dp2::CONNECTOR, SDR)]).is_err());
        kms.pause();
        kms.reset(&[(dp2::CONNECTOR, SDR)])
            .expect_err("refused while paused");
        drop(kms);
        assert_eq!(
            journal.take(),
            [
                TtyEntry::KmsPause,
                TtyEntry::KmsActivate,
                TtyEntry::KmsPause,
                TtyEntry::KmsReset,
                TtyEntry::KmsPause
            ]
        );
    }

    /// The app is dropped without its exit (a start that failed after the HDR state was
    /// written, or a bug): the SDR default is written, then the device is paused, and the
    /// blob of the HDR metadata is gone.
    #[test]
    fn a_device_dropped_while_showing_hdr_is_restored_before_the_pause() {
        let journal = TtyJournal::new();
        let census = Census::default();
        let base = census.snapshot();
        let mut kms = device_counted(&journal, &census);
        let color = kms.color_kms();
        kms.apply(&hdr()).unwrap();
        journal.take();

        let ((), log) = capture(|| drop(kms));

        assert_eq!(
            journal.take(),
            [TtyEntry::ColorApply(SDR), TtyEntry::KmsPause]
        );
        assert_eq!(shown(&color), SHOWS_SDR);
        let restored = one_line(&log, "color restore ok");
        assert_eq!(restored.level, Level::INFO);
        assert!(restored.field("read_back").is_some(), "{restored:?}");
        assert!(color.borrow().owned_blobs().is_empty());
        assert_census_eq!(base, census.snapshot());
    }

    #[test]
    fn a_panic_unwinding_through_the_device_restores_it_before_the_pause() {
        let journal = TtyJournal::new();
        let mut color = None;

        let unwound = catch_unwind(AssertUnwindSafe(|| {
            let mut kms = device(&journal);
            color = Some(kms.color_kms());
            kms.apply(&hdr()).unwrap();
            panic!("a bug while the HDR state is shown");
        }));

        assert!(unwound.is_err());
        assert_eq!(
            journal.take(),
            [
                TtyEntry::ColorApply(hdr()),
                TtyEntry::ColorApply(SDR),
                TtyEntry::KmsPause
            ]
        );
        assert_eq!(shown(&color.expect("the device was made")), SHOWS_SDR);
    }

    /// The exit lets the device go by `release`; should its restore panic, the unwinding
    /// still pauses the device as it drops it (Smithay must not drop an active device).
    #[test]
    fn a_release_that_panics_still_leaves_the_device_paused() {
        let journal = TtyJournal::new();

        let unwound = catch_unwind(AssertUnwindSafe(|| {
            let mut kms = device(&journal);
            let color = kms.color_kms();
            kms.apply(&hdr()).unwrap();
            // The restore cannot borrow the fake KMS for its commit: it panics.
            let _borrowed = color.borrow();
            kms.release();
        }));

        assert!(unwound.is_err());
        assert_eq!(
            journal.take(),
            [
                TtyEntry::ColorApply(hdr()),
                TtyEntry::ColorApply(SDR),
                TtyEntry::KmsPause
            ]
        );
    }

    /// logind took the DRM master before the pause reached kokeWM: nothing can be written,
    /// and the next master (the desktop) writes its own color.
    #[test]
    fn letting_a_paused_device_go_commits_nothing_and_logs_the_lost_session() {
        let journal = TtyJournal::new();
        let mut kms = device(&journal);
        let color = kms.color_kms();
        kms.apply(&hdr()).unwrap();
        kms.pause();
        let commits = color.borrow().commits().len();
        journal.take();

        let ((), log) = capture(|| kms.release());

        assert_eq!(color.borrow().commits().len(), commits, "nothing committed");
        assert_eq!(
            journal.take(),
            [TtyEntry::ColorApply(SDR)],
            "paused already"
        );
        assert_eq!(
            one_line(&log, "color restore skipped: session paused").level,
            Level::INFO
        );
        assert!(log.lines("color restore ok").is_empty());
        let ((), log) = capture(|| drop(kms));
        assert!(journal.take().is_empty(), "let go once");
        assert!(
            log.lines("color restore skipped: session paused")
                .is_empty()
        );
        // B3-05 (Z16): nothing on the paused fd; the blob goes with it.
        assert!(color.borrow().calls_while_paused().is_empty());
        assert_eq!(
            color.borrow().owned_blobs().len(),
            1,
            "left to the fd's close"
        );
    }

    /// B3-05 (M3-0 Z16): the seat paused the session while HDR was shown, and kokeWM ends
    /// there. libseat's device is not to be used once paused, so letting it go issues no
    /// ioctl on its fd: the metadata blob is left to the fd's close (the kernel destroys a
    /// file's blobs then), and the census no longer counts it.
    #[test]
    fn a_paused_device_let_go_leaves_its_blob_to_the_fd_close() {
        let journal = TtyJournal::new();
        let census = Census::default();
        let base = census.snapshot();
        let mut kms = device_counted(&journal, &census);
        let color = kms.color_kms();
        kms.apply(&hdr()).unwrap();
        let held = color.borrow().owned_blobs();
        assert_eq!(held.len(), 1, "the premise: HDR holds a metadata blob");
        kms.pause();

        drop(kms);

        let color = color.borrow();
        assert!(
            color.calls_while_paused().is_empty(),
            "ioctls on the paused fd: {:?}",
            color.calls_while_paused()
        );
        assert_eq!(color.owned_blobs(), held, "left to the fd's close");
        assert_census_eq!(base, census.snapshot());
    }

    #[test]
    fn a_restore_refused_for_want_of_the_drm_master_is_a_lost_session() {
        let journal = TtyJournal::new();
        let mut kms = device(&journal);
        let color = kms.color_kms();
        kms.apply(&hdr()).unwrap();
        color
            .borrow_mut()
            .refuse_next(CommitMode::Test, Errno::ACCESS);
        journal.take();

        let ((), log) = capture(|| drop(kms));

        assert_eq!(
            journal.take(),
            [TtyEntry::ColorApply(SDR), TtyEntry::KmsPause]
        );
        one_line(&log, "color restore skipped: session paused");
    }

    /// KMS refuses the SDR default: the failure is logged and the device paused all the
    /// same; the blob is left to the fd's close (B3-05, Z16), with no ioctl after the pause.
    #[test]
    fn a_restore_kms_refuses_is_an_error_and_the_device_is_paused() {
        let journal = TtyJournal::new();
        let mut kms = device(&journal);
        let color = kms.color_kms();
        kms.apply(&hdr()).unwrap();
        color
            .borrow_mut()
            .refuse_next(CommitMode::Blocking, Errno::INVAL);
        journal.take();

        let ((), log) = capture(|| drop(kms));

        assert_eq!(
            journal.take(),
            [TtyEntry::ColorApply(SDR), TtyEntry::KmsPause]
        );
        assert_eq!(one_line(&log, "color restore failed").level, Level::ERROR);
        assert!(color.borrow().calls_while_paused().is_empty());
        assert_eq!(
            color.borrow().owned_blobs().len(),
            1,
            "the blob goes with the fd"
        );
    }

    /// An SDR session ends without a color commit (each one is a modeset on i915).
    #[test]
    fn an_sdr_device_is_let_go_without_a_color_commit() {
        let journal = TtyJournal::new();
        let mut kms = device(&journal);
        let color = kms.color_kms();
        kms.apply(&SDR).unwrap();
        let commits = color.borrow().commits().len();
        journal.take();

        let ((), log) = capture(|| drop(kms));

        assert_eq!(journal.take(), [TtyEntry::KmsPause]);
        assert_eq!(color.borrow().commits().len(), commits);
        assert!(log.lines("color restore ok").is_empty());
    }

    /// M1b T3: the debug HDR pattern is made for the output's HDR choice (its EDID's
    /// luminance and the user's SDR white), or for plan 3's defaults without one.
    #[test]
    fn the_hdr_pattern_is_made_for_the_hdr_choice() {
        use koke_color::Nits;

        use super::hdr::ColorSchedule;
        use super::hdr_toggle::HdrSchedule;
        use super::{PatternColor, pattern_color};
        use crate::app::tty::color::HdrMode;
        use crate::output::configure::ColorOverrides;
        use crate::testkit::fake_color_kms::dp2_sink;

        let white = Nits::new(100.0).expect("a luminance");
        let schedule = |initial| HdrSchedule::new(initial, Vec::new()).expect("a schedule");
        let hdr = ColorSchedule::new(
            schedule(HdrMode::On),
            Some(&dp2_sink()),
            ColorOverrides {
                reference_white: Some(white),
                ..ColorOverrides::default()
            },
        )
        .expect("DP-2 takes PQ");
        let sdr = ColorSchedule::new(schedule(HdrMode::Off), None, ColorOverrides::default())
            .expect("SDR");

        let pattern = pattern_color(&hdr);
        assert_eq!(pattern.reference_white, white);
        assert_eq!(pattern.display.peak.get(), 1107.1);
        assert_eq!(pattern.display.max_frame_average.get(), 972.2);
        assert_eq!(pattern_color(&sdr), PatternColor::nominal());
    }

    /// An EDID that cannot be read is taken as none, with a WARN (a start that asks for HDR
    /// of it then fails as for a sink without HDR, `start`).
    #[test]
    fn an_edid_that_cannot_be_read_is_taken_as_none() {
        use std::io;

        use super::{EDID_UNREAD, edid_or_none};
        use crate::backend::tty::error::TtyError;

        let unread = Err(TtyError::Query(io::Error::other("the blob is gone")));

        let (edid, log) = capture(|| edid_or_none(unread));

        assert_eq!(edid, None);
        assert_eq!(one_line(&log, EDID_UNREAD).level, Level::WARN);
        assert_eq!(edid_or_none(Ok(Some(vec![1, 2]))), Some(vec![1, 2]));
    }
}

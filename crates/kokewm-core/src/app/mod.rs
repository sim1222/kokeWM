// SPDX-License-Identifier: GPL-3.0-or-later
//! The composition root: Smithay protocol state, the window registry and the census, wired together.

pub(crate) mod actions;
mod activation;
mod agent;
mod agent_delivery;
mod agent_transport;
mod agent_ui;
mod arrange;
mod capture;
mod census_curve;
pub mod census_keys;
mod cli;
mod client;
mod client_fds;
mod clock;
mod clock_log;
pub(crate) mod color;
pub(crate) mod completion;
mod compositor;
mod config;
mod content_rate;
mod control;
mod cursor;
mod damage_route;
mod deadline;
mod debug_scene;
mod declared_copy;
mod decoration;
mod defaults;
mod deferred;
mod dirs;
pub(crate) mod dmabuf;
mod dnd;
mod drawn_roots;
pub(crate) mod effects;
mod immediate;
/// The default package for fx's own look tests on the declared path (J-6280).
#[cfg(test)]
pub(crate) use effects::declared::default_package;
/// The tests' default package's Wobbly (the wire fixture `simulation-default`), for fx's
/// measurement of it.
#[cfg(test)]
pub(crate) use effects::simulations::default_wobbly;
mod entry;
mod env_import;
mod explicit_sync;
mod fd_limit;
#[cfg(test)]
mod fd_loss_tests;
pub(crate) mod fd_pressure;
mod focus;
mod frame_callbacks;
mod frame_counts;
#[cfg(all(test, feature = "testkit"))]
mod frame_loop;
mod frame_times;
mod globals;
pub(crate) mod headless;
mod idle;
mod ime;
mod ime_service;
mod implicit_sync;
pub(crate) mod in_flight;
pub(crate) mod input;
mod interactive;
mod ipc;
mod launch;
mod layers;
mod line_budget;
mod lock;
pub(crate) mod nested;
mod output;
mod output_bindings;
mod output_change;
mod output_config;
mod output_planes;
mod outputs;
mod overview;
mod overview_draw;
mod pointer_surfaces;
mod policy;
mod policy_host;
mod popups;
mod portal;
mod power;
mod preferred_scale;
mod present_failures;
mod presentation;
mod profiles;
#[cfg(test)]
pub(crate) use profiles::file::Document as OutputDocument;
mod rebuild_host;
mod recovery;
mod redraw;
mod render_device;
#[cfg(all(test, feature = "gpu-tests"))]
pub(crate) use render_device::startup_client_check;
mod render_starts;
pub(crate) mod runtime;
mod scanout_holds;
pub(crate) mod screencast;
mod screenshot;
mod seat;
pub(crate) mod security_context;
mod selfcheck;
mod services;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "G3 wires the declared table; the copy and the end to end are round 2's (JOIN)"
    )
)]
mod shaders;
mod shell;
mod sleep;
pub(crate) mod stats;
mod stop;
pub(crate) mod supervisor;
pub(crate) mod thumbnails;
mod toplevel_icons;
mod toplevel_list;
mod transitions;
mod trial;
pub(crate) mod tty;
pub(crate) mod ui;
mod vrr;
mod vulkan_driver;
pub(crate) mod wake;
pub(crate) mod window_layers;
mod windows;
mod workspaces;
mod xdg_foreign;
mod xdg_shell;
mod xwayland;

#[cfg(all(test, feature = "gpu-tests"))]
mod gpu_tests;

use std::io;
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use koke_resource::census::Census;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::utils::Serial;

use crate::wm::txn::Transactions;
use crate::wm::{WindowId, Windows};
pub use cli::{CliError, Command, LaunchConfig};
use client::{AddedClient, ClientCaps, ClientState};
use clock::MonotonicClock;
pub use config::ConfigCheck;
#[cfg(test)]
pub(crate) use control::{BackendControl, ConfigureMode, ControlError};
#[cfg(feature = "testkit")]
pub(crate) use declared_copy::{copy_stage, default_effect_standing_for};
pub(crate) use deferred::Deferred;
#[cfg(feature = "testkit")]
pub(crate) use deferred::{
    AppData, DmabufImporter, ImportFailed, clean_up_ended, process_deferred,
};
pub use dirs::InstallLayout;
pub use entry::{LaunchError, run};
/// The process of the unit that holds the graphical session (`kokewm
/// --hold-graphical-session`; fix 4, CX4-1).
pub use env_import::session_holder::{FLAG as HOLD_SESSION_FLAG, main as hold_session};
/// The trampoline every process kokeWM starts goes through once kokeWM raised its open-file
/// limit (`kokewm --exec-with-open-files`; judgment-log 135).
pub use fd_limit::{FLAG as EXEC_WITH_OPEN_FILES_FLAG, exec_with_open_files};
use globals::Globals;
use implicit_sync::FencedPlanes;
use input::InputState;
use interactive::InteractiveState;
use policy::PolicyLink;
#[cfg(test)]
pub(crate) use power::{PowerAnswer, PowerAsk};
use redraw::{RedrawRequests, ShownFirst};
use seat::AppSeat;
pub use selfcheck::ExitStatus;
#[cfg(test)]
pub(crate) use selfcheck::changes_across_pause;
/// The checking child of users' shaders (`kokewm --check-spirv`; m7-plan 4.7).
pub use shaders::child::{FLAG as CHECK_SPIRV_FLAG, main as check_spirv};
pub use shaders::pipeline_helper::{FLAG as MAKE_PIPELINE_FLAG, main as make_pipeline};
/// The Vulkan driver of the GPU the TTY backend opens, for the session's launcher (`kokewm
/// --vulkan-driver`; judgment-log 143.4).
pub use vulkan_driver::{FLAG as VULKAN_DRIVER_FLAG, main as print_vulkan_driver};
pub use windows::WindowRecord;

/// A client connection could not be added to the display.
#[derive(Debug, thiserror::Error)]
#[error("cannot accept the Wayland client connection")]
pub struct InsertClientError(#[from] io::Error);

/// The compositor state that Wayland requests are dispatched to.
pub struct State {
    display: DisplayHandle,
    census: Census,
    /// The protocol globals, by concern.
    globals: Globals,
    /// The seat and its keyboard and pointer.
    seat: AppSeat,
    agent: agent::Control,
    agent_seats: agent_delivery::AgentSeats,
    agent_ui: agent_ui::AgentUi,
    /// The pointer's cursor (`app::cursor`).
    cursor: cursor::PointerCursor,
    /// The drag between clients in progress (`app::dnd`).
    drag: Option<dnd::Drag>,
    /// The release just handled dropped a drag where a client took it (`app::dnd`).
    drop_taken: bool,
    /// Where input goes, and what it asked of the backend.
    input: InputState,
    deferred: Deferred,
    /// The clients' dmabufs' census (`app::dmabuf::buffers`).
    dmabuf_buffers: dmabuf::buffers::DmabufBuffers,
    /// Which levels of the open-file limit were told (`app::fd_pressure`).
    fd_pressure: fd_pressure::FdPressure,
    /// Which dmabuf plane fds carry an implicit fence that commits wait for.
    fenced_planes: FencedPlanes,
    /// Tests: how many of the next fence waits fail as they are made (`app::implicit_sync`).
    #[cfg(test)]
    fence_waits_to_fail: usize,
    /// Tests: how many of the next fence waits the loop refuses to register
    /// (`app::implicit_sync`).
    #[cfg(test)]
    fence_registrations_to_refuse: usize,
    /// The windows and the window manager's state of them.
    windows: Windows<WindowRecord>,
    /// The batches of window operations that wait for new sizes (`app::arrange`).
    txns: Transactions<Serial, arrange::Held>,
    /// The user's move or resize of a window (`app::interactive`).
    interactive: InteractiveState,
    /// The outputs windows are shown on, set by the backend.
    outputs: outputs::Outputs,
    /// The `wl_output`s clients bound of each output (`app::output_bindings`).
    output_bindings: output_bindings::OutputBindings,
    /// The window-management policy.
    policy: PolicyLink,
    /// The windows' popups and their grab.
    popups: popups::Popups,
    /// The time the policy's requests are made at.
    clock: MonotonicClock,
    redraw: RedrawRequests,
    /// The client commits the outputs' next frames show first (`app::redraw`).
    shown_first: ShownFirst,
    /// The windows each output's frames drew (`app::drawn_roots`).
    drawn_roots: drawn_roots::DrawnRoots,
    /// Every commit asks every output (the equivalence tests' comparison side:
    /// `app::damage_route`).
    #[cfg(test)]
    route_everything: bool,
    /// How the windows look as they animate, and the ghosts of closed ones (`crate::fx`;
    /// `app::windows::visual`, `app::windows::closing`).
    fx: crate::fx::Fx<windows::closing::FxImage>,
    /// kokeWM's revisions of the policy's declared effects (`app::effects::declared`).
    declared_revisions: effects::declared::Revisions,
    /// kokeWM's revisions of the declared simulations and fx's copies of them.
    declared_simulations: effects::simulations::Simulations,
    /// kokeWM's revisions of the declared overview modes, their checked copies and their CPU
    /// watch (`app::overview::modes`).
    declared_overviews: overview::modes::OverviewModes,
    /// The closed windows' ghosts whose seeds wait for the renderer (`app::windows::closing`).
    closing: windows::closing::Closing,
    /// Which heavy effects the scenes and submissions used (`app::effects`).
    effect_uses: effects::EffectUses,
    /// The transitions of the changes nothing else animates (config.toml's `[animations]`).
    transition_defaults: crate::fx::TransitionDefaults,
    /// How the panels of the overlay layer fade in (config.toml's `[animations]`).
    layer_fade: crate::fx::TransitionChoice,
    /// The element of the start's fade on every output (`SceneSnapshot::fade`).
    startup_fade: smithay::backend::renderer::element::Id,
    /// The test animates as configured (`app::windows::visual`).
    #[cfg(test)]
    animate_as_configured: bool,
    /// The outputs whose latest frame drew a window in motion but showed nothing new: they
    /// ask for their next frame at their next refresh (`app::windows::visual`).
    animation_ticks: std::collections::BTreeSet<crate::input::OutputId>,
    /// The target of each output's latest scene, until its frame is told drawn: whether the
    /// frame drew a decoration in motion is judged there (`app::windows::visual`, GR-04).
    animation_targets: std::collections::BTreeMap<crate::input::OutputId, koke_time::MonoTime>,
    /// Who answers the frame callbacks that no output paces (`app::frame_callbacks`).
    frame_callbacks: frame_callbacks::FrameCallbacks,
    /// The presentation feedback of the frames in flight (`app::presentation`).
    presentation: presentation::Presentation,
    /// The configuration (`app::config`).
    config: config::ConfigSlot,
    /// The draw path's side of the windows' UI decorations (`app::ui::paint::decorations`;
    /// m6-plan U4).
    ui_paint: ui::paint::decorations::UiPaint<crate::vk_smithay::texture::VkTexture>,
    /// The session lock (`app::lock`).
    lock: lock::SessionLock,
    /// The seat's idleness and its watchers (`app::idle`).
    idle: idle::Idle,
    /// The text inputs and the input method (`app::ime`).
    ime: ime::Ime,
    /// The activations waiting and the focus-steal prevention (`app::activation`).
    activations: activation::Activations,
    /// How the changes kokeWM makes are to be animated, as chosen (`app::transitions`).
    transitions: transitions::Transitions,
    /// The layer surfaces beside the outputs' layer maps (`app::layers`).
    layers: layers::Layers,
    /// What the outputs' power is to become, and the clients' power controls
    /// (`app::power`).
    power: power::PowerState,
    /// The toplevel list other programs read (`app::toplevel_list`).
    toplevel_list: toplevel_list::ToplevelList,
    /// The taskbars of wlr-foreign-toplevel (`app::shell::toplevels::taskbars`).
    taskbars: shell::toplevels::taskbars::Taskbars,
    /// The workspaces taskbars see and activate (`app::workspaces`).
    workspaces: workspaces::Workspaces,
    /// The capture globals and sessions (`app::capture`).
    capture: capture::Capture,
    /// The D-Bus faces the outputs' changes are told to (`app::portal`).
    portal: portal::PortalLink,
    /// The screen casts over PipeWire (`app::screencast`).
    screencast: screencast::Screencast,
    /// The sandboxes' listening sockets (`app::security_context`).
    security_contexts: security_context::SecurityContexts,
    /// The machine's sleep the outputs are got ready for (`app::sleep`).
    sleep: sleep::SleepState,
    /// The screenshots being taken for the D-Bus faces (`app::screenshot`).
    screenshots: screenshot::Screenshots,
    /// The heavy effects' trial markers and budget (`app::effects`).
    effects: effects::Effects,
    /// The drag of a built-in effect's pointer binding going on (wrot's turn).
    effect_drags: effects::EffectDrags,
    /// The lines annotate drew (`app::effects::annotate`).
    sketches: effects::Sketches,
    /// The outputs' post-processing (`app::effects::post`).
    posts: effects::Posts,
    /// The overview modes (`app::overview`).
    overview: overview::Overview,
    /// What the declared overview modes drew on each output (`app::overview_draw`).
    declared_draw: overview_draw::DeclaredDraw,
    /// The image descriptions, the surfaces' color and their preferred descriptions
    /// (`app::color`).
    color: color::ColorState,
    /// The heads output-management clients are told, and their configurations
    /// (`app::shell::heads`).
    heads: shell::heads::served::ServedHeads,
    /// The IPC connections that subscribed to the events (`app::ipc`).
    ipc_events: ipc::Subscriptions,
    /// The windows' decorations of the UI trees (`app::ui::drive`).
    ui: ui::drive::UiDrive,
}

impl State {
    /// Creates the protocol globals on `display` and counts resources in `census`.
    ///
    /// The seat has its keyboard (xkbcommon's default keymap until `set_xkb`) and pointer.
    /// The key bindings are the built-in configuration's with FloatingPolicy's on top, Super
    /// being Mod, until the backend starts the configuration (`start_config`). The dmabuf
    /// global appears once the renderer's formats are known.
    pub fn new(display: &DisplayHandle, census: Census) -> Self {
        let globals = Globals::new(display);
        let seat = AppSeat::new(display);
        let cursor = cursor::PointerCursor::new(&census);
        let toplevel_list = toplevel_list::ToplevelList::new(
            display,
            toplevel_list::launch_generation(koke_time::Clock::now(&MonotonicClock)),
        );
        let capture = capture::Capture::new(display, &census);
        let workspaces = workspaces::Workspaces::new(display, &census);
        let screencast = screencast::Screencast::new(&census);
        let color = color::ColorState::new(&census);
        let policy = PolicyLink::new(&census);
        let ui_paint = ui::paint::decorations::UiPaint::new(
            &census,
            ui::text_cache::worker::session_fonts(koke_text::Families::default(), None),
        );
        let heads = shell::heads::served::ServedHeads::new(display, &census);
        let ipc_events = ipc::Subscriptions::new(&census);
        let dmabuf_buffers = dmabuf::buffers::DmabufBuffers::new(&census);
        let mut state = Self {
            display: display.clone(),
            census,
            globals,
            seat,
            agent: agent::Control::default(),
            agent_seats: agent_delivery::AgentSeats::default(),
            agent_ui: agent_ui::AgentUi::default(),
            cursor,
            drag: None,
            drop_taken: false,
            input: InputState::default(),
            deferred: Deferred::default(),
            dmabuf_buffers,
            fd_pressure: fd_pressure::FdPressure::default(),
            fenced_planes: FencedPlanes::default(),
            #[cfg(test)]
            fence_waits_to_fail: 0,
            #[cfg(test)]
            fence_registrations_to_refuse: 0,
            windows: Windows::default(),
            txns: Transactions::default(),
            interactive: InteractiveState::default(),
            outputs: outputs::Outputs::default(),
            output_bindings: output_bindings::OutputBindings::default(),
            policy,
            popups: popups::Popups::default(),
            clock: MonotonicClock,
            redraw: RedrawRequests::default(),
            shown_first: ShownFirst::default(),
            drawn_roots: drawn_roots::DrawnRoots::default(),
            #[cfg(test)]
            route_everything: false,
            fx: effects::declared::metered_fx(),
            declared_revisions: effects::declared::Revisions::default(),
            declared_simulations: effects::simulations::Simulations::default(),
            declared_overviews: overview::modes::OverviewModes::default(),
            closing: windows::closing::Closing::default(),
            effect_uses: effects::EffectUses::default(),
            transition_defaults: crate::fx::TransitionDefaults::AT_ONCE,
            layer_fade: crate::fx::TransitionChoice::AtOnce,
            startup_fade: smithay::backend::renderer::element::Id::new(),
            #[cfg(test)]
            animate_as_configured: false,
            animation_ticks: std::collections::BTreeSet::new(),
            animation_targets: std::collections::BTreeMap::new(),
            frame_callbacks: frame_callbacks::FrameCallbacks::default(),
            presentation: presentation::Presentation::default(),
            config: config::ConfigSlot::default(),
            ui_paint,
            lock: lock::SessionLock::default(),
            idle: idle::Idle::new(display),
            ime: ime::Ime::new(display),
            activations: activation::Activations::default(),
            transitions: transitions::Transitions::default(),
            layers: layers::Layers::default(),
            power: power::PowerState::new(display),
            toplevel_list,
            taskbars: shell::toplevels::taskbars::Taskbars::new(display),
            workspaces,
            capture,
            portal: portal::PortalLink::default(),
            screencast,
            security_contexts: security_context::SecurityContexts::new(display),
            sleep: sleep::SleepState::default(),
            screenshots: screenshot::Screenshots::default(),
            effects: effects::Effects::default(),
            effect_drags: effects::EffectDrags::default(),
            sketches: effects::Sketches::default(),
            posts: effects::Posts::default(),
            overview: overview::Overview::default(),
            declared_draw: overview_draw::DeclaredDraw::default(),
            color,
            heads,
            ipc_events,
            ui: ui::drive::UiDrive::default(),
        };
        state.set_binding_base(state.config_bindings().table.clone());
        // The gate's markers are off until the session starts them: Alt+Tab is the policy's.
        state.follow_switcher_keys();
        state
    }

    /// Adds a client connected over `stream` (as the listening socket does: the client
    /// holds the ordinary [`ClientCaps`]).
    pub fn insert_client(&mut self, stream: UnixStream) -> Result<ClientId, InsertClientError> {
        Ok(self.insert_client_with(stream, ClientCaps::ORDINARY)?.id)
    }

    /// Adds a client connected over `stream` that holds `caps`.
    pub(crate) fn insert_client_with(
        &mut self,
        stream: UnixStream,
        caps: ClientCaps,
    ) -> Result<AddedClient, InsertClientError> {
        let data = ClientState::new(&self.census)?.with_caps(caps);
        self.insert_client_data(stream, data)
    }

    /// Adds a client connected over `stream` whose data is `data`.
    fn insert_client_data(
        &mut self,
        stream: UnixStream,
        data: ClientState,
    ) -> Result<AddedClient, InsertClientError> {
        let pid = rustix::net::sockopt::socket_peercred(&stream)
            .ok()
            .and_then(|peer| u32::try_from(peer.pid.as_raw_nonzero().get()).ok());
        let data = Arc::new(data.with_pid(pid));
        let departure = data.watch_departure()?;
        let client = self.display.insert_client(stream, data)?;
        Ok(AddedClient {
            id: client.id(),
            departure,
        })
    }

    /// Brings up to date what other programs are shown of the windows and the outputs: the
    /// toplevel list (`app::toplevel_list`), the workspaces (`app::workspaces`), the capture
    /// sessions' sources (`app::capture`), then which shared windows wear their decoration's
    /// Captured look (`app::capture`'s, set on the decorations: `app::ui::drive`), and the
    /// surfaces' preferred image descriptions (`app::color`). Every loop iteration calls it
    /// before the clients are flushed.
    pub(crate) fn refresh_published(&mut self) {
        self.publish_toplevels();
        self.publish_workspaces();
        self.follow_capture_sources();
        for (window, on) in self.follow_shared_windows() {
            self.decoration_captured(window, on);
        }
        let now = koke_time::Clock::now(&self.clock);
        let moving: Vec<WindowId> = (self.frame_shared_windows().into_iter())
            .filter(|&window| self.decoration_moves(window, now))
            .collect();
        self.follow_frame_motion(now, &moving);
        self.tell_preferred_changes();
    }

    /// The census this state counts its resources in.
    pub fn census(&self) -> &Census {
        &self.census
    }

    /// The windows of all clients.
    pub fn windows(&self) -> &Windows<WindowRecord> {
        &self.windows
    }

    /// True if window `id` has a committed buffer. False for a stale id.
    pub fn is_mapped(&self, id: WindowId) -> bool {
        self.windows.get(id).is_some_and(windows::has_buffer)
    }

    /// The renderer contexts each toplevel and layer surface keeps a texture or a commit
    /// mark for (Smithay patch 8): 1 for a surface drawn since the latest device rebuild.
    #[cfg(test)]
    pub(crate) fn renderer_contexts_per_surface(&self) -> Vec<usize> {
        use smithay::backend::renderer::utils::with_renderer_surface_state;
        let toplevels = self.windows.iter().filter_map(|(_, record)| {
            record
                .window()
                .toplevel()
                .map(|toplevel| toplevel.wl_surface().clone())
        });
        let layers = self.layer_roots().into_iter().map(|(_, surface)| surface);
        toplevels
            .chain(layers)
            .map(|surface| {
                with_renderer_surface_state(&surface, |s| s.renderer_context_count()).unwrap_or(0)
            })
            .collect()
    }
}

smithay::delegate_dispatch2!(State);

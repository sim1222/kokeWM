// SPDX-License-Identifier: GPL-3.0-or-later
//! A scripted Wayland client that drives xdg_toplevel lifecycles against a [`Fixture`](super::fixture::Fixture).
//!
//! The client never blocks: it only sends requests and processes the events the
//! fixture pumps to it. Dropping it closes the connection.

use std::fs::File;
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixStream;
use std::path::Path;

use rustix::fs::{MemfdFlags, memfd_create};
use smithay::backend::allocator::Fourcc;
use wayland_client::backend::WaylandError;
use wayland_client::protocol::wl_buffer::{self, WlBuffer};
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_data_device_manager::WlDataDeviceManager;
use wayland_client::protocol::wl_display::WlDisplay;
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_region::WlRegion;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_subcompositor::WlSubcompositor;
use wayland_client::protocol::wl_subsurface::WlSubsurface;
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::{
    ConnectError, Connection, Dispatch, DispatchError, EventQueue, QueueHandle, WEnum,
    delegate_noop, event_created_child,
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_buffer_params_v1::{
    self, ZwpLinuxBufferParamsV1,
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_feedback_v1::{
    self, ZwpLinuxDmabufFeedbackV1,
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1;
#[cfg(test)]
use wayland_protocols::wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};
#[cfg(test)]
use wayland_protocols::xdg::toplevel_icon::v1::client::{
    xdg_toplevel_icon_manager_v1::{self, XdgToplevelIconManagerV1},
    xdg_toplevel_icon_v1::XdgToplevelIconV1,
};

mod activation;
mod alpha_modifier;
mod capture;
mod color;
mod color_output;
mod color_representation;
mod constraints;
mod content_type;
mod cursor;
mod data_control;
mod decoration;
mod foreign;
mod gestures;
mod idle;
mod input_method;
mod layer;
mod lock;
mod manage;
mod output_management;
mod output_power;
mod popup;
mod primary;
mod scale;
mod seat;
mod security_context;
mod shortcuts;
mod syncobj;
mod taskbar;
#[cfg(test)]
mod tearing_control;
mod text_input;
mod timing;
mod toplevel_list;
mod virtual_keyboard;
mod virtual_pointer;
mod workspace;
mod xdg_output;

pub use activation::{ClientToken, TokenSpec};
pub use capture::{
    CaptureConstraints, CaptureFrameState, ClientCapture, ClientCaptureFrame, CursorEvent,
    CursorTold, ReadyFrame,
};
pub use color::{
    ClientColorFeedback, ClientColorManager, ClientColorOutput, ClientColorSurface,
    ClientImageDescription, ClientInformation, ClientParams, ColorManagerEvent,
    ImageDescriptionEvent, InformationEvent, ParamsRequest, PreferredEvent,
};
pub use color_output::OutputColorEvent;
pub use color_representation::{
    ClientRepresentation, ClientRepresentationManager, RepresentationOffer,
};
pub use constraints::{ClientConstraint, ConstraintEvent, ConstraintLifetime, RelativeMotion};
pub use content_type::ContentKind;
pub use cursor::CursorShape;
pub use data_control::ControlledSelection;
pub use decoration::{DecorationMode, KdeDecorationMode};
pub use foreign::{ClientExport, ClientImport, ForeignVersion};
pub use gestures::ReceivedGesture;
pub use idle::{ClientIdleInhibitor, ClientIdleNotification, IdleEvent};
pub use input_method::{ClientInputPopup, GrabEvent, ImEvent, ImRequest};
pub use layer::{ClientLayerSurface, LayerSpec};
pub use lock::ClientLockSurface;
pub use manage::ResizeEdge;
pub use output_management::{
    ClientConfiguration, ClientConfigurationHead, ClientHead, ClientMode, ClientOutputManager,
    OutputManagementEvent, ToldHead, ToldMode,
};
pub use output_power::{ClientOutputPower, OutputPowerEvent, POWER_OFF, POWER_ON};
pub use popup::{ClientPopup, ClientSurface, PopupConfigure, PopupParent, PopupSpec};
pub use scale::PreferredScales;
pub use seat::{DragEvent, SeatEvent, SourceEvent};
pub use security_context::SandboxSpec;
pub use shortcuts::ClientShortcutsInhibitor;
pub use syncobj::{ClientTimeline, TimelinePoint};
pub use taskbar::{ClientTaskbar, RectangleOn, TaskbarEvent, TaskbarRequest, TaskbarToplevel};
pub use text_input::{ClientTextInput, TextInputEvent, TextInputRequest};
pub use timing::{ClientFeedback, FeedbackEvent, PresentedFeedback};
pub use toplevel_list::ForeignToplevel;
pub use workspace::{
    CAN_ACTIVATE, ClientWorkspaces, ToldGroup, ToldWorkspace, WORKSPACE_ACTIVE, WorkspaceEvent,
};
pub use xdg_output::{ClientXdgOutput, XdgOutputEvent};

const BUFFER_WIDTH: i32 = 64;
const BUFFER_HEIGHT: i32 = 48;
const BYTES_PER_PIXEL: i32 = 4;
const STRIDE: i32 = BUFFER_WIDTH * BYTES_PER_PIXEL;

/// The length of the single plane of every dmabuf the client creates (XRGB8888, LINEAR,
/// the same size as its shm buffers).
pub const DMABUF_PLANE_LEN: u64 = (STRIDE * BUFFER_HEIGHT) as u64;

/// The row stride of a [`ShmContents::Pattern`] buffer: its rows are padded by 16 bytes.
pub const PATTERN_STRIDE: i32 = STRIDE + 16;
/// Where a [`ShmContents::Pattern`] buffer starts in its pool (not at a row boundary).
pub const PATTERN_OFFSET: i32 = 4 * PATTERN_STRIDE + 12;
/// The length of the pool of a [`ShmContents::Pattern`] buffer.
pub const PATTERN_POOL_LEN: i32 = PATTERN_OFFSET + PATTERN_STRIDE * BUFFER_HEIGHT;

/// The byte at offset `i` of the pool of a [`ShmContents::Pattern`] buffer: it differs
/// between neighbouring bytes and between rows, including the padding and the bytes before
/// the buffer.
pub fn pattern_byte(i: usize) -> u8 {
    (i * 7 + i / PATTERN_STRIDE as usize) as u8
}

/// What the shm buffer of a toplevel holds (ARGB8888, 64x48 unless a variant says otherwise).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShmContents {
    /// Every byte is zero (transparent black); the buffer starts the pool, rows of 256
    /// bytes.
    #[default]
    Zero,
    /// Every byte of the pool is [`pattern_byte`] of its offset; the buffer starts at
    /// [`PATTERN_OFFSET`], rows of [`PATTERN_STRIDE`] bytes.
    Pattern,
    /// Every byte of the pool is [`pattern_byte`] of its offset; the buffer is `width` x
    /// `height`, starts the pool and has unpadded rows. It is committed with the damage of
    /// the others (the first 64x48 pixels): for tests that read the buffer, not its picture.
    SizedPattern {
        /// The width in pixels.
        width: i32,
        /// The height in pixels.
        height: i32,
    },
    /// As [`ShmContents::Pattern`], in `format` (ARGB8888 or XRGB8888, the formats every
    /// compositor advertises).
    PatternIn(wl_shm::Format),
    /// A pool that is never written (it reads as zeros, and its file has no pages until
    /// read) holding a `width` x `height` buffer of rows of `stride` bytes at its start.
    Sparse {
        /// The width in pixels.
        width: i32,
        /// The height in pixels.
        height: i32,
        /// The bytes of a row.
        stride: i32,
    },
    /// As [`ShmContents::Sparse`], with the buffer `offset` bytes into the pool.
    SparseAt {
        /// The width in pixels.
        width: i32,
        /// The height in pixels.
        height: i32,
        /// Where the buffer starts in the pool, in bytes.
        offset: i32,
        /// The bytes of a row.
        stride: i32,
    },
    /// Opaque white (every byte 0xff), the brightest SDR content; the buffer is `width` x
    /// `height`, starts the pool and has unpadded rows. A new surface's first buffer is
    /// shown whole, whatever its damage (the others' first 64x48 pixels).
    White {
        /// The width in pixels.
        width: i32,
        /// The height in pixels.
        height: i32,
    },
    /// An opaque checker of single pixels, white where x + y is even and black elsewhere
    /// (the sharpest SDR content: any blur or half-pixel shift greys it); laid out and shown
    /// as [`ShmContents::White`].
    Checker {
        /// The width in pixels.
        width: i32,
        /// The height in pixels.
        height: i32,
    },
}

/// A failure of the test client.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The connection could not be set up.
    #[error("cannot connect to the compositor")]
    Connect(#[from] ConnectError),
    /// Reading or writing the connection failed, e.g. after a protocol error.
    #[error("the Wayland connection failed")]
    Wayland(#[from] WaylandError),
    /// Dispatching received events failed.
    #[error("dispatching events failed")]
    Dispatch(#[from] DispatchError),
    /// The compositor did not advertise a global the client needs.
    #[error("the compositor did not advertise {0}")]
    MissingGlobal(&'static str),
    /// The toplevel has not received a configure to acknowledge.
    #[error("the toplevel has not been configured")]
    NotConfigured,
    /// The toplevel handle does not belong to a live toplevel of this client.
    #[error("unknown toplevel")]
    UnknownToplevel,
    /// The shared-memory file of a buffer could not be created or changed.
    #[error("cannot create or change a shared-memory buffer")]
    Buffer(#[source] io::Error),
    /// The buffer handle does not name a created buffer of this client.
    #[error("the buffer does not exist or was not created")]
    UnknownBuffer,
    /// The subsurface handle does not belong to a subsurface of this client.
    #[error("unknown subsurface")]
    UnknownSubsurface,
    /// The popup handle does not belong to a live popup of this client.
    #[error("unknown popup")]
    UnknownPopup,
    /// A grab needs the serial of a key or button press, and none came.
    #[error("no key or button press came to grab with")]
    NoInputSerial,
    /// No bound wl_output has the name asked for.
    #[error("no output of that name")]
    UnknownOutput,
    /// The client holds no session lock (none asked for, or it was unlocked or destroyed).
    #[error("no session lock")]
    NoSessionLock,
    /// The lock surface handle does not belong to a lock surface of this client.
    #[error("unknown lock surface")]
    UnknownLockSurface,
    /// The layer surface handle does not belong to a layer surface of this client.
    #[error("unknown layer surface")]
    UnknownLayerSurface,
    /// The text input handle does not belong to a live text input of this client.
    #[error("unknown text input")]
    UnknownTextInput,
    /// The client has no input method (none created, or it destroyed it).
    #[error("no input method")]
    NoInputMethod,
    /// The input popup handle does not belong to a popup surface of this client.
    #[error("unknown input popup")]
    UnknownInputPopup,
    /// The activation token handle does not belong to a token this client asked for.
    #[error("unknown activation token")]
    UnknownToken,
    /// The client has no virtual keyboard (none created, or it destroyed it).
    #[error("no virtual keyboard")]
    NoVirtualKeyboard,
    /// The file of a virtual keyboard's keymap could not be made.
    #[error("cannot make a keymap file")]
    Keymap(#[source] io::Error),
    /// The surface has no fifo object, or no commit timer, made for it.
    #[error("the surface has no fifo object or commit timer")]
    NoTimingObject,
    /// The timeline handle does not name a timeline this client imported.
    #[error("unknown timeline")]
    UnknownTimeline,
}

/// A toplevel created by a [`TestClient`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClientToplevel(usize);

/// A subsurface created by a [`TestClient`], desynchronized unless
/// [`TestClient::set_subsurface_sync`] makes it synchronized.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClientSubsurface(usize);

/// Where [`TestClient::place_subsurface`] puts a subsurface: just above or just below the
/// surface it names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    /// `wl_subsurface.place_above`.
    Above,
    /// `wl_subsurface.place_below`.
    Below,
}

/// A dmabuf buffer created by a [`TestClient`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClientBuffer(usize);

/// An shm buffer created by a [`TestClient`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ShmBufferId(usize);

/// An `xdg_toplevel.configure`, as completed by its `xdg_surface.configure`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ToplevelConfigure {
    /// The suggested size (0 lets the client choose).
    pub size: (i32, i32),
    /// The state list has `fullscreen`.
    pub fullscreen: bool,
    /// The state list has `maximized`.
    pub maximized: bool,
}

/// One plane of a [`DmabufSpec`].
#[derive(Debug)]
pub struct DmabufSpecPlane {
    /// The plane's fd (any fd: the compositor's import check decides).
    pub fd: OwnedFd,
    /// The offset of the plane in the fd.
    pub offset: u32,
    /// The row stride of the plane.
    pub stride: u32,
}

/// A dmabuf buffer to create.
#[derive(Debug)]
pub struct DmabufSpec {
    /// The width in pixels.
    pub width: i32,
    /// The height in pixels.
    pub height: i32,
    /// The DRM fourcc.
    pub fourcc: u32,
    /// The DRM format modifier.
    pub modifier: u64,
    /// The planes, in order.
    pub planes: Vec<DmabufSpecPlane>,
}

/// How a dmabuf buffer is created.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DmabufCreate {
    /// `create_immed`, keeping the params object: the buffer exists at once, and a failed
    /// import kills the client with a protocol error on the params.
    Immediate,
    /// `create_immed`, then the params are destroyed at once, as Mesa does. A failed import
    /// still kills the client, but no error event reaches it (its target is gone): the
    /// connection just closes.
    ImmediateDiscardingParams,
    /// `create`: the compositor answers with `created` or `failed`.
    Async,
}

/// Where a dmabuf buffer's creation stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BufferState {
    /// `create` was sent and not yet answered.
    Pending,
    /// The wl_buffer exists.
    Created,
    /// The compositor answered `failed`.
    Failed,
}

/// The default dmabuf feedback, as received.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DmabufFeedbackReport {
    /// The main device (`dev_t`).
    pub main_device: u64,
    /// The tranches in the order received.
    pub tranches: Vec<FeedbackTranche>,
}

/// One tranche of a [`DmabufFeedbackReport`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FeedbackTranche {
    /// The target device (`dev_t`).
    pub target_device: u64,
    /// True if the tranche has the scanout flag.
    pub scanout: bool,
    /// The (fourcc, modifier) pairs of the tranche.
    pub formats: Vec<(u32, u64)>,
}

/// A Wayland client connected to a fixture.
pub struct TestClient {
    queue: EventQueue<Events>,
    events: Events,
    display: WlDisplay,
}

#[derive(Default)]
struct Events {
    globals: Vec<(String, u32)>,
    compositor: Option<WlCompositor>,
    subcompositor: Option<WlSubcompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    #[cfg(test)]
    icon_manager: Option<XdgToplevelIconManagerV1>,
    #[cfg(test)]
    icon_sizes: Vec<i32>,
    #[cfg(test)]
    single_pixel: Option<WpSinglePixelBufferManagerV1>,
    seat: Option<WlSeat>,
    seat_version: u32,
    seat_capabilities: Option<u32>,
    /// The seat's keyboard and pointer and what they received, and the clipboard.
    seat_devices: seat::SeatDevices,
    /// The pointer's cursor the client sets.
    cursor: cursor::ClientCursor,
    /// The scales its surfaces are told, and its viewports.
    scales: scale::ClientScales,
    data_device_manager: Option<WlDataDeviceManager>,
    /// The clipboard as a clipboard manager sees it.
    data_control: data_control::DataControl,
    /// The primary selection.
    primary: primary::PrimarySelection,
    /// The activation tokens asked for.
    activation: activation::Activation,
    /// The toplevels exported and imported.
    foreign: foreign::Foreign,
    /// The toplevel list (ext-foreign-toplevel-list) and what it told.
    toplevel_list: toplevel_list::ToplevelList,
    /// The output managers (wlr-output-management), their objects and what they told.
    output_management: output_management::OutputManagementObjects,
    /// The taskbars (wlr-foreign-toplevel-management) and what they were told.
    taskbars: taskbar::Taskbars,
    /// The workspace managers (ext-workspace) and what they told.
    workspaces: workspace::Workspaces,
    /// The capture sources, sessions and frames.
    capture: capture::CaptureObjects,
    /// The decoration managers and the toplevels' decorations.
    decorations: decoration::Decorations,
    /// The pointer's constraints and relative pointer.
    constraints: constraints::ClientConstraints,
    /// The shortcuts inhibitors.
    inhibitors: shortcuts::ClientInhibitors,
    /// The pointer's gestures.
    gestures: gestures::ClientGestures,
    /// The session lock and its surfaces.
    lock: lock::LockObjects,
    /// The layer shell and the layer surfaces.
    layers: layer::LayerObjects,
    /// The idle notifications and inhibitors.
    idle: idle::IdleObjects,
    /// The output power manager and controls (wlr-output-power-management).
    output_powers: output_power::OutputPowers,
    /// The xdg_output manager and the xdg_outputs.
    xdg_outputs: xdg_output::XdgOutputs,
    /// The presentation feedback, fifo barriers and commit timers.
    timing: timing::Timing,
    /// What the surfaces say they show.
    content_types: content_type::ContentTypes,
    #[cfg(test)]
    tearing: Option<tearing_control::Manager>,
    /// What the surfaces multiply their alpha by.
    alpha_modifiers: alpha_modifier::AlphaModifiers,
    /// The color managers and image descriptions, and what they were told.
    color: color::ColorObjects,
    /// The color-representation manager and the surfaces' objects.
    representation: color_representation::RepresentationObjects,
    /// The outputs' color objects, their descriptions, and what they and the outputs said.
    color_outputs: color_output::ColorOutputs,
    /// The explicit sync timelines and surfaces.
    syncobj: syncobj::SyncobjObjects,
    /// The text inputs and what they received.
    text_inputs: text_input::TextInputs,
    /// The input method and what it received.
    input_methods: input_method::InputMethods,
    /// The virtual keyboard.
    virtual_keyboards: virtual_keyboard::VirtualKeyboards,
    virtual_pointer: Option<virtual_pointer::Manager>,
    /// The security-context manager, as a sandbox's launcher binds it.
    security_context_manager: Option<
        wayland_protocols::wp::security_context::v1::client::wp_security_context_manager_v1::WpSecurityContextManagerV1,
    >,
    dmabuf: Option<ZwpLinuxDmabufV1>,
    output_scale: Option<i32>,
    /// Every bound wl_output.
    outputs: Vec<BoundOutput>,
    /// The (surface, output) pairs of every `wl_surface.enter` not yet undone by a leave.
    entered: Vec<(WlSurface, WlOutput)>,
    /// How many `wl_surface.enter` and `leave` events came, for all surfaces.
    output_events: usize,
    feedback: FeedbackCollector,
    /// The dmabuf feedback of each surface asked for, by surface.
    surface_feedback: Vec<(ClientSurface, FeedbackCollector)>,
    toplevels: Vec<Option<Toplevel>>,
    popups: Vec<Option<popup::Popup>>,
    /// The surface of the popup hidden last, which the next popup takes.
    hidden_popup_surface: Option<WlSurface>,
    /// The popups the compositor dismissed, in order.
    popups_done: Vec<ClientPopup>,
    subsurfaces: Vec<Subsurface>,
    dmabufs: Vec<ClientDmabuf>,
    shm_buffers: usize,
    released_shm: Vec<ShmBufferId>,
    syncs_done: u64,
    syncs_sent: u64,
}

/// Collects the events of a dmabuf feedback object until `done`.
#[derive(Default)]
struct FeedbackCollector {
    table: Vec<(u32, u64)>,
    received: DmabufFeedbackReport,
    tranche: FeedbackTranche,
    done: Option<DmabufFeedbackReport>,
    /// How many feedbacks were done.
    dones: usize,
}

/// The surface a dmabuf feedback object is of.
struct SurfaceFeedback(ClientSurface);

/// A bound wl_output and what it advertised last.
struct BoundOutput {
    output: WlOutput,
    scale: Option<i32>,
    /// From wl_output v4 on.
    name: Option<String>,
    /// The registry, and the name and version of the global it was bound from.
    global: Option<(WlRegistry, u32, u32)>,
}

struct ClientDmabuf {
    state: DmabufCreation,
    _planes: Vec<OwnedFd>,
    /// The compositor released the buffer (`wl_buffer.release`) since it was last attached.
    released: bool,
    /// How many `wl_buffer.release` events the buffer received in all.
    releases: usize,
}

/// The key of a dmabuf a [`TestClient`] created at once (`create_immed`): its
/// `wl_buffer.release` events are counted.
#[derive(Copy, Clone, Debug)]
struct ImmedDmabuf(usize);

enum DmabufCreation {
    Pending,
    Created(WlBuffer),
    Failed,
}

struct Toplevel {
    surface: WlSurface,
    role: Option<ToplevelRole>,
    configure: Option<u32>,
    /// The toplevel configure waiting for its `xdg_surface.configure`.
    pending_configure: ToplevelConfigure,
    last_configure: Option<ToplevelConfigure>,
    /// The state list of the toplevel configure waiting for its `xdg_surface.configure`
    /// has `activated`.
    pending_activated: bool,
    /// The latest configure (acknowledged or not) has `activated`.
    activated: bool,
    /// The state list of the toplevel configure waiting for its `xdg_surface.configure`
    /// has `resizing`.
    pending_resizing: bool,
    /// The latest configure (acknowledged or not) has `resizing`.
    resizing: bool,
    /// The tiled states (left, right, top, bottom) of the toplevel configure waiting for its
    /// `xdg_surface.configure`.
    pending_tiled: [bool; 4],
    /// The latest configure's (acknowledged or not) tiled states.
    tiled: [bool; 4],
    /// Every configure received, with its serial, in order.
    configures: Vec<(u32, ToplevelConfigure)>,
    /// The tiled states of each of [`Self::configures`].
    tiled_configures: Vec<[bool; 4]>,
    /// The compositor asked the toplevel to close.
    close_requested: bool,
    buffer: Option<ShmBuffer>,
    /// Replaced shm buffers kept alive (see [`TestClient::attach_shm`]).
    replaced: Vec<ShmBuffer>,
    frames_done: usize,
}

struct ToplevelRole {
    xdg_surface: XdgSurface,
    xdg_toplevel: XdgToplevel,
}

struct Subsurface {
    surface: WlSurface,
    role: WlSubsurface,
    buffer: Option<ShmBuffer>,
    frames_done: usize,
}

struct ShmBuffer {
    id: ShmBufferId,
    pool: WlShmPool,
    buffer: WlBuffer,
    file: File,
}

/// The user data of a frame callback: the toplevel it was requested for.
struct FrameRequest(usize);

/// The user data of a subsurface's frame callback: the subsurface it was requested for.
struct SubsurfaceFrameRequest(usize);

impl TestClient {
    #[cfg(test)]
    pub(crate) fn toplevel_icon_sizes(&self) -> Vec<i32> {
        let mut sizes = self.events.icon_sizes.clone();
        sizes.sort_unstable();
        sizes
    }

    #[cfg(test)]
    pub(crate) fn set_toplevel_icon(
        &self,
        toplevel: ClientToplevel,
        name: Option<&str>,
        buffers: &[(i32, i32, wl_shm::Format, [u8; 4])],
    ) -> Result<(), ClientError> {
        let manager = self.events.icon_manager.as_ref().unwrap();
        let qh = self.queue.handle();
        let icon = manager.create_icon(&qh, ());
        if let Some(name) = name {
            icon.set_name(name.to_owned());
        }
        let mut attached = Vec::new();
        for &(edge, scale, format, pixel) in buffers {
            let file = File::from(memfd_create("koke-test-icon", MemfdFlags::CLOEXEC).unwrap());
            let bytes = pixel.repeat((edge * edge) as usize);
            file.write_all_at(&bytes, 0).unwrap();
            let pool = self
                .events
                .shm()?
                .create_pool(file.as_fd(), bytes.len() as i32, &qh, ());
            let buffer = pool.create_buffer(0, edge, edge, edge * 4, format, &qh, ShmBufferId(0));
            icon.add_buffer(&buffer, scale);
            attached.push(buffer);
            pool.destroy();
        }
        manager.set_icon(self.xdg_toplevel(toplevel)?, Some(&icon));
        icon.destroy();
        for buffer in attached {
            buffer.destroy();
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn clear_toplevel_icon(&self, toplevel: ClientToplevel) -> Result<(), ClientError> {
        self.events
            .icon_manager
            .as_ref()
            .unwrap()
            .set_icon(self.xdg_toplevel(toplevel)?, None);
        Ok(())
    }

    pub(crate) fn new(stream: UnixStream) -> Result<Self, ClientError> {
        Self::new_with_seat_version(stream, 5)
    }

    pub(super) fn new_with_seat_version(
        stream: UnixStream,
        seat_version: u32,
    ) -> Result<Self, ClientError> {
        let connection = Connection::from_socket(stream)?;
        let queue = connection.new_event_queue();
        let display = connection.display();
        display.get_registry(&queue.handle(), ());
        Ok(Self {
            queue,
            events: Events {
                seat_version,
                ..Events::default()
            },
            display,
        })
    }

    /// Connects to the compositor listening at `path` (a compositor in another process),
    /// and waits with blocking round trips until the globals are bound.
    pub fn connect_socket(path: &Path) -> Result<Self, ClientError> {
        let stream =
            UnixStream::connect(path).map_err(|e| ClientError::Wayland(WaylandError::Io(e)))?;
        Self::connect_stream(stream)
    }

    /// Connects over `stream` to a compositor in another process (a sandbox's listening
    /// socket, say), and waits with blocking round trips until the globals are bound.
    pub fn connect_stream(stream: UnixStream) -> Result<Self, ClientError> {
        let mut client = Self::new(stream)?;
        client.roundtrip_blocking()?;
        client.roundtrip_blocking()?;
        if !client.has_globals() {
            return Err(ClientError::MissingGlobal(
                "wl_compositor, wl_shm or xdg_wm_base",
            ));
        }
        Ok(client)
    }

    /// Blocks until the compositor has processed every request sent so far and this client
    /// has received the events sent in response. Only for a compositor in another thread or
    /// process: a fixture on this thread never answers.
    pub fn roundtrip_blocking(&mut self) -> Result<(), ClientError> {
        self.queue.roundtrip(&mut self.events)?;
        Ok(())
    }

    /// Creates a surface with the xdg_toplevel role and commits it without a buffer.
    pub fn create_toplevel(&mut self) -> Result<ClientToplevel, ClientError> {
        let toplevel = self.create_toplevel_without_commit()?;
        self.commit(toplevel)?;
        Ok(toplevel)
    }

    /// Creates a surface with the xdg_toplevel role but leaves its initial commit to
    /// [`Self::commit`], so that requests can go before it.
    pub fn create_toplevel_without_commit(&mut self) -> Result<ClientToplevel, ClientError> {
        let qh = self.queue.handle();
        let compositor = self.events.compositor()?;
        let wm_base = self.events.wm_base()?;
        let key = self.events.toplevels.len();
        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, key);
        let xdg_toplevel = xdg_surface.get_toplevel(&qh, key);
        self.events.toplevels.push(Some(Toplevel {
            surface,
            role: Some(ToplevelRole {
                xdg_surface,
                xdg_toplevel,
            }),
            configure: None,
            pending_configure: ToplevelConfigure::default(),
            last_configure: None,
            pending_activated: false,
            activated: false,
            pending_resizing: false,
            resizing: false,
            pending_tiled: [false; 4],
            tiled: [false; 4],
            tiled_configures: Vec::new(),
            configures: Vec::new(),
            close_requested: false,
            buffer: None,
            replaced: Vec::new(),
            frames_done: 0,
        }));
        Ok(ClientToplevel(key))
    }

    /// The latest configure `toplevel` received (acknowledged or not).
    pub fn last_configure(&self, toplevel: ClientToplevel) -> Option<ToplevelConfigure> {
        self.events.toplevel(toplevel)?.last_configure
    }

    /// Whether the latest configure of `toplevel` shows it as activated (it has the
    /// keyboard).
    pub fn is_activated(&self, toplevel: ClientToplevel) -> bool {
        self.events.toplevel(toplevel).is_some_and(|t| t.activated)
    }

    /// Whether the compositor asked `toplevel` to close (`xdg_toplevel.close`).
    pub fn close_requested(&self, toplevel: ClientToplevel) -> bool {
        self.events
            .toplevel(toplevel)
            .is_some_and(|t| t.close_requested)
    }

    /// Requests a frame callback on `toplevel`'s surface and commits (nothing else changes).
    pub fn request_frame(&mut self, toplevel: ClientToplevel) -> Result<(), ClientError> {
        let qh = self.queue.handle();
        let t = self
            .events
            .toplevel(toplevel)
            .ok_or(ClientError::UnknownToplevel)?;
        t.surface.frame(&qh, FrameRequest(toplevel.0));
        t.surface.commit();
        Ok(())
    }

    /// The integer scale the compositor's output advertises (`wl_output.scale`), once
    /// received; with several outputs, the one received last. A client draws at it.
    pub fn output_scale(&self) -> Option<i32> {
        self.events.output_scale
    }

    /// The `wl_output.scale` of each output `toplevel`'s surface is on (entered and not
    /// left), which a client picks its buffer scale from.
    pub fn entered_output_scales(&self, toplevel: ClientToplevel) -> Vec<i32> {
        self.events
            .toplevel(toplevel)
            .map_or_else(Vec::new, |t| self.events.entered_output_scales(&t.surface))
    }

    /// Like [`Self::entered_output_scales`], for a subsurface.
    pub fn subsurface_output_scales(&self, subsurface: ClientSubsurface) -> Vec<i32> {
        self.events
            .subsurfaces
            .get(subsurface.0)
            .map_or_else(Vec::new, |s| self.events.entered_output_scales(&s.surface))
    }

    /// The `wl_output.name` of each output `toplevel`'s surface is on (entered and not
    /// left), sorted; an empty name for an output that has not sent one.
    pub fn entered_output_names(&self, toplevel: ClientToplevel) -> Vec<String> {
        self.events
            .toplevel(toplevel)
            .map_or_else(Vec::new, |t| self.events.entered_output_names(&t.surface))
    }

    /// The `wl_output.name` of the output `toplevel`'s surface entered last among those it
    /// is on: the one a client such as mpv takes as its own (mpv's display rate is its
    /// refresh). `None` while it is on none; empty for an output that sent no name.
    pub fn last_entered_output_name(&self, toplevel: ClientToplevel) -> Option<String> {
        let toplevel = self.events.toplevel(toplevel)?;
        self.events
            .entered_outputs(&toplevel.surface)
            .last()
            .map(|bound| bound.and_then(|b| b.name.clone()).unwrap_or_default())
    }

    /// Like [`Self::entered_output_names`], for a subsurface.
    pub fn subsurface_output_names(&self, subsurface: ClientSubsurface) -> Vec<String> {
        self.events
            .subsurfaces
            .get(subsurface.0)
            .map_or_else(Vec::new, |s| self.events.entered_output_names(&s.surface))
    }

    /// How many `wl_surface.enter` and `leave` events the client received, for all its
    /// surfaces.
    pub fn output_events(&self) -> usize {
        self.events.output_events
    }

    /// Creates a desynchronized subsurface of `parent` (a toplevel's surface, the cursor
    /// surface, ...) at `at` (in `parent`'s surface coordinates). It and its position apply
    /// with `parent`'s next commit ([`Self::commit`], [`Self::commit_cursor_surface`]).
    pub fn create_subsurface(
        &mut self,
        parent: impl Into<ClientSurface>,
        at: (i32, i32),
    ) -> Result<ClientSubsurface, ClientError> {
        let qh = self.queue.handle();
        let compositor = self.events.compositor()?;
        let subcompositor = self
            .events
            .subcompositor
            .clone()
            .ok_or(ClientError::MissingGlobal("wl_subcompositor"))?;
        let parent = self.events.wl_surface(parent.into())?;
        let surface = compositor.create_surface(&qh, ());
        let role = subcompositor.get_subsurface(&surface, parent, &qh, ());
        role.set_position(at.0, at.1);
        role.set_desync();
        self.events.subsurfaces.push(Subsurface {
            surface,
            role,
            buffer: None,
            frames_done: 0,
        });
        Ok(ClientSubsurface(self.events.subsurfaces.len() - 1))
    }

    /// Attaches a new shm buffer holding `contents` to `subsurface` and commits it (which
    /// applies at once while the subsurface is desynchronized).
    pub fn attach_subsurface_shm(
        &mut self,
        subsurface: ClientSubsurface,
        contents: ShmContents,
    ) -> Result<(), ClientError> {
        let qh = self.queue.handle();
        let shm = self.events.shm()?;
        let id = self.events.next_shm_id();
        let s = self
            .events
            .subsurfaces
            .get_mut(subsurface.0)
            .ok_or(ClientError::UnknownSubsurface)?;
        let buffer = ShmBuffer::new(&shm, &qh, contents, id)?;
        commit_buffer(&s.surface, &buffer.buffer);
        if let Some(old) = s.buffer.replace(buffer) {
            old.destroy();
        }
        Ok(())
    }

    /// Attaches the created dmabuf `buffer` to `subsurface` and commits (which applies at
    /// once while the subsurface is desynchronized).
    pub fn attach_subsurface_buffer(
        &mut self,
        subsurface: ClientSubsurface,
        buffer: ClientBuffer,
    ) -> Result<(), ClientError> {
        let wl_buffer = self.events.attached_dmabuf(buffer)?;
        let s = self
            .events
            .subsurfaces
            .get(subsurface.0)
            .ok_or(ClientError::UnknownSubsurface)?;
        commit_buffer(&s.surface, &wl_buffer);
        Ok(())
    }

    /// Moves `subsurface` to `at` (in its parent's surface coordinates); it applies with the
    /// parent's next commit ([`Self::commit`]).
    pub fn set_subsurface_position(
        &mut self,
        subsurface: ClientSubsurface,
        at: (i32, i32),
    ) -> Result<(), ClientError> {
        let s = self
            .events
            .subsurfaces
            .get(subsurface.0)
            .ok_or(ClientError::UnknownSubsurface)?;
        s.role.set_position(at.0, at.1);
        Ok(())
    }

    /// Attaches no buffer to `subsurface` and commits (which unmaps it, at once while it is
    /// desynchronized).
    pub fn unmap_subsurface(&mut self, subsurface: ClientSubsurface) -> Result<(), ClientError> {
        let s = self
            .events
            .subsurfaces
            .get(subsurface.0)
            .ok_or(ClientError::UnknownSubsurface)?;
        s.surface.attach(None, 0, 0);
        s.surface.commit();
        Ok(())
    }

    /// Commits `subsurface`'s surface without changing it: while it is synchronized, the
    /// commit queues its state until its parent's next commit.
    pub fn commit_subsurface(&mut self, subsurface: ClientSubsurface) -> Result<(), ClientError> {
        let s = self
            .events
            .subsurfaces
            .get(subsurface.0)
            .ok_or(ClientError::UnknownSubsurface)?;
        s.surface.commit();
        Ok(())
    }

    /// The protocol id of `subsurface`'s wl_surface, which a new object may take once the
    /// surface is destroyed.
    pub fn subsurface_protocol_id(&self, subsurface: ClientSubsurface) -> Result<u32, ClientError> {
        let s = self
            .events
            .subsurfaces
            .get(subsurface.0)
            .ok_or(ClientError::UnknownSubsurface)?;
        Ok(wayland_client::Proxy::id(&s.surface).protocol_id())
    }

    /// Like [`Self::create_subsurface`] at (0, 0), on a wl_surface that takes the protocol id
    /// `id`, freed by the destruction of the object that had it: a new object takes the
    /// lowest free id, so new wl_surfaces are made until one takes `id` (the others, of lower
    /// free ids, stay unused). `None` if none of 64 does.
    pub fn create_subsurface_on_id(
        &mut self,
        parent: impl Into<ClientSurface>,
        id: u32,
    ) -> Result<Option<ClientSubsurface>, ClientError> {
        let qh = self.queue.handle();
        let compositor = self.events.compositor()?;
        let subcompositor = self
            .events
            .subcompositor
            .clone()
            .ok_or(ClientError::MissingGlobal("wl_subcompositor"))?;
        let parent = self.events.wl_surface(parent.into())?.clone();
        let Some(surface) = (0..64)
            .map(|_| compositor.create_surface(&qh, ()))
            .find(|surface| wayland_client::Proxy::id(surface).protocol_id() == id)
        else {
            return Ok(None);
        };
        let role = subcompositor.get_subsurface(&surface, &parent, &qh, ());
        role.set_desync();
        self.events.subsurfaces.push(Subsurface {
            surface,
            role,
            buffer: None,
            frames_done: 0,
        });
        Ok(Some(ClientSubsurface(self.events.subsurfaces.len() - 1)))
    }

    /// Makes `subsurface` synchronized (`sync`), so that its commits apply with its
    /// parent's next commit, or desynchronized again.
    pub fn set_subsurface_sync(
        &mut self,
        subsurface: ClientSubsurface,
        sync: bool,
    ) -> Result<(), ClientError> {
        let s = self
            .events
            .subsurfaces
            .get(subsurface.0)
            .ok_or(ClientError::UnknownSubsurface)?;
        if sync {
            s.role.set_sync();
        } else {
            s.role.set_desync();
        }
        Ok(())
    }

    /// Places `subsurface` just above or below `sibling` in its parent's stack, which the
    /// protocol takes from the parent's next commit (the vendored Smithay applies it at once).
    /// `sibling` is a sibling subsurface or the parent's surface; any other surface, the
    /// subsurface's own included, is a protocol error (`wl_subsurface.bad_surface`).
    pub fn place_subsurface(
        &mut self,
        subsurface: ClientSubsurface,
        placement: Placement,
        sibling: impl Into<ClientSurface>,
    ) -> Result<(), ClientError> {
        let s = self
            .events
            .subsurfaces
            .get(subsurface.0)
            .ok_or(ClientError::UnknownSubsurface)?;
        let sibling = self.events.wl_surface(sibling.into())?;
        match placement {
            Placement::Above => s.role.place_above(sibling),
            Placement::Below => s.role.place_below(sibling),
        }
        Ok(())
    }

    /// Destroys `subsurface`'s wl_subsurface and keeps its wl_surface (and the state it
    /// committed), as a client that unparents a surface to use it again later: the surface
    /// is an orphan then, a surface of no parent.
    pub fn destroy_subsurface_role(
        &mut self,
        subsurface: ClientSubsurface,
    ) -> Result<(), ClientError> {
        let s = self
            .events
            .subsurfaces
            .get(subsurface.0)
            .ok_or(ClientError::UnknownSubsurface)?;
        s.role.destroy();
        Ok(())
    }

    /// Destroys `subsurface`'s wl_surface and keeps its wl_subsurface, which can then only be
    /// destroyed ([`Self::destroy_subsurface_role`]).
    pub fn destroy_subsurface_surface(
        &mut self,
        subsurface: ClientSubsurface,
    ) -> Result<(), ClientError> {
        let s = self
            .events
            .subsurfaces
            .get(subsurface.0)
            .ok_or(ClientError::UnknownSubsurface)?;
        s.surface.destroy();
        Ok(())
    }

    /// Makes the surface of `subsurface`, whose wl_subsurface was destroyed
    /// ([`Self::destroy_subsurface_role`]), a subsurface of `parent` again, in the mode a new
    /// subsurface starts in (synchronized): its position (0, 0) applies with `parent`'s next
    /// commit.
    pub fn make_subsurface_again(
        &mut self,
        subsurface: ClientSubsurface,
        parent: impl Into<ClientSurface>,
    ) -> Result<(), ClientError> {
        let qh = self.queue.handle();
        let subcompositor = self
            .events
            .subcompositor
            .clone()
            .ok_or(ClientError::MissingGlobal("wl_subcompositor"))?;
        let parent = self.events.wl_surface(parent.into())?.clone();
        let s = self
            .events
            .subsurfaces
            .get_mut(subsurface.0)
            .ok_or(ClientError::UnknownSubsurface)?;
        s.role = subcompositor.get_subsurface(&s.surface, &parent, &qh, ());
        Ok(())
    }

    /// Requests a frame callback on `subsurface`'s surface and commits (nothing else
    /// changes).
    pub fn request_subsurface_frame(
        &mut self,
        subsurface: ClientSubsurface,
    ) -> Result<(), ClientError> {
        let qh = self.queue.handle();
        let s = self
            .events
            .subsurfaces
            .get(subsurface.0)
            .ok_or(ClientError::UnknownSubsurface)?;
        s.surface.frame(&qh, SubsurfaceFrameRequest(subsurface.0));
        s.surface.commit();
        Ok(())
    }

    /// How many frame callbacks of `subsurface` are done.
    pub fn subsurface_frames_done(&self, subsurface: ClientSubsurface) -> usize {
        self.events
            .subsurfaces
            .get(subsurface.0)
            .map_or(0, |s| s.frames_done)
    }

    /// Commits `toplevel`'s surface without changing it (applying, e.g., new subsurfaces).
    pub fn commit(&mut self, toplevel: ClientToplevel) -> Result<(), ClientError> {
        self.events
            .toplevel(toplevel)
            .ok_or(ClientError::UnknownToplevel)?
            .surface
            .commit();
        Ok(())
    }

    /// How many frame callbacks of `toplevel` are done.
    pub fn frames_done(&self, toplevel: ClientToplevel) -> usize {
        self.events.toplevel(toplevel).map_or(0, |t| t.frames_done)
    }

    /// The shm buffer `toplevel` shows.
    pub fn shm_buffer(&self, toplevel: ClientToplevel) -> Option<ShmBufferId> {
        Some(self.events.toplevel(toplevel)?.buffer.as_ref()?.id)
    }

    /// True once the compositor released `buffer` (`wl_buffer.release`).
    pub fn is_released(&self, buffer: ShmBufferId) -> bool {
        self.events.released_shm.contains(&buffer)
    }

    /// Attaches a new shm buffer holding `contents` and commits, without a configure to
    /// acknowledge. The replaced buffer stays alive (until the toplevel is destroyed), so
    /// its release can be observed with [`Self::is_released`].
    pub fn attach_shm(
        &mut self,
        toplevel: ClientToplevel,
        contents: ShmContents,
    ) -> Result<ShmBufferId, ClientError> {
        let qh = self.queue.handle();
        let shm = self.events.shm()?;
        let id = self.events.next_shm_id();
        let buffer = ShmBuffer::new(&shm, &qh, contents, id)?;
        let t = self
            .events
            .toplevel_mut(toplevel)
            .ok_or(ClientError::UnknownToplevel)?;
        commit_buffer(&t.surface, &buffer.buffer);
        if let Some(old) = t.buffer.replace(buffer) {
            t.replaced.push(old);
        }
        Ok(id)
    }

    /// Inverts every byte of `toplevel`'s shm pool, then commits the same buffer again with
    /// only `rect` (`[x, y, w, h]` in buffer coordinates) damaged. The bytes outside `rect`
    /// change too, so a compositor that uploads only the damage keeps showing the old bytes
    /// there.
    pub fn rewrite(&mut self, toplevel: ClientToplevel, rect: [i32; 4]) -> Result<(), ClientError> {
        let t = self
            .events
            .toplevel(toplevel)
            .ok_or(ClientError::UnknownToplevel)?;
        let buffer = t.buffer.as_ref().ok_or(ClientError::UnknownBuffer)?;
        buffer.invert().map_err(ClientError::Buffer)?;
        let [x, y, w, h] = rect;
        t.surface.attach(Some(&buffer.buffer), 0, 0);
        t.surface.damage_buffer(x, y, w, h);
        t.surface.commit();
        Ok(())
    }

    /// Fills `toplevel`'s shm pool with `pixel` (its B, G, R and A bytes, as ARGB8888 lays
    /// them out), the whole of a buffer that starts its pool and has unpadded rows (as
    /// [`ShmContents::White`]'s), then commits the same buffer again with only `rect`
    /// (`[x, y, w, h]` in buffer coordinates) damaged: a client that draws each frame whole
    /// in the buffer it shows, as a video player does. Unlike [`Self::rewrite`], it does
    /// not read the pool, so that a large buffer can be drawn at an output's refresh.
    pub fn fill(
        &mut self,
        toplevel: ClientToplevel,
        pixel: [u8; 4],
        rect: [i32; 4],
    ) -> Result<(), ClientError> {
        let t = self
            .events
            .toplevel(toplevel)
            .ok_or(ClientError::UnknownToplevel)?;
        let buffer = t.buffer.as_ref().ok_or(ClientError::UnknownBuffer)?;
        let len = usize::try_from(buffer.file.metadata().map_err(ClientError::Buffer)?.len())
            .map_err(|e| ClientError::Buffer(io::Error::other(e)))?;
        let mut bytes = pixel.repeat(len.div_ceil(pixel.len()));
        bytes.truncate(len);
        buffer
            .file
            .write_all_at(&bytes, 0)
            .map_err(ClientError::Buffer)?;
        let [x, y, w, h] = rect;
        t.surface.attach(Some(&buffer.buffer), 0, 0);
        t.surface.damage_buffer(x, y, w, h);
        t.surface.commit();
        Ok(())
    }

    /// Writes `pixel` (its B, G, R and A bytes, as ARGB8888 lays them out) at the start of
    /// `toplevel`'s shm pool, the first pixel of a buffer that starts its pool (as
    /// [`ShmContents::White`]'s), then commits the buffer again with that pixel damaged and a
    /// frame callback requested: a client that draws a new frame at each callback, each
    /// frame told apart by its first pixel.
    pub fn stamp(&mut self, toplevel: ClientToplevel, pixel: [u8; 4]) -> Result<(), ClientError> {
        let qh = self.queue.handle();
        let t = self
            .events
            .toplevel(toplevel)
            .ok_or(ClientError::UnknownToplevel)?;
        let buffer = t.buffer.as_ref().ok_or(ClientError::UnknownBuffer)?;
        buffer
            .file
            .write_all_at(&pixel, 0)
            .map_err(ClientError::Buffer)?;
        t.surface.attach(Some(&buffer.buffer), 0, 0);
        t.surface.damage_buffer(0, 0, 1, 1);
        t.surface.frame(&qh, FrameRequest(toplevel.0));
        t.surface.commit();
        Ok(())
    }

    /// Commits `toplevel`'s shm buffer again, unchanged, with `rect` (`[x, y, w, h]` in
    /// buffer coordinates) damaged and a frame callback requested: a client that draws
    /// again, without the cost of drawing, as a terminal under a flood of output does.
    pub fn redraw(&mut self, toplevel: ClientToplevel, rect: [i32; 4]) -> Result<(), ClientError> {
        let qh = self.queue.handle();
        let t = self
            .events
            .toplevel(toplevel)
            .ok_or(ClientError::UnknownToplevel)?;
        let buffer = t.buffer.as_ref().ok_or(ClientError::UnknownBuffer)?;
        let [x, y, w, h] = rect;
        t.surface.attach(Some(&buffer.buffer), 0, 0);
        t.surface.damage_buffer(x, y, w, h);
        t.surface.frame(&qh, FrameRequest(toplevel.0));
        t.surface.commit();
        Ok(())
    }

    /// Commits `toplevel`'s shm buffer again, unchanged, with each of `rects` (`[x, y, w,
    /// h]` in surface coordinates: `wl_surface.damage`, whatever the numbers, as a
    /// misbehaving client may) damaged and a frame callback requested.
    pub fn redraw_surface(
        &mut self,
        toplevel: ClientToplevel,
        rects: &[[i32; 4]],
    ) -> Result<(), ClientError> {
        let qh = self.queue.handle();
        let t = self
            .events
            .toplevel(toplevel)
            .ok_or(ClientError::UnknownToplevel)?;
        let buffer = t.buffer.as_ref().ok_or(ClientError::UnknownBuffer)?;
        t.surface.attach(Some(&buffer.buffer), 0, 0);
        for &[x, y, w, h] in rects {
            t.surface.damage(x, y, w, h);
        }
        t.surface.frame(&qh, FrameRequest(toplevel.0));
        t.surface.commit();
        Ok(())
    }

    /// Truncates the file of `toplevel`'s shm pool to `len` bytes without telling the
    /// compositor, as a misbehaving client may: its mapping of the pool then faults past
    /// the new end of the file.
    pub fn truncate_shm_pool(
        &mut self,
        toplevel: ClientToplevel,
        len: u64,
    ) -> Result<(), ClientError> {
        self.shown_shm(toplevel)?
            .file
            .set_len(len)
            .map_err(ClientError::Buffer)
    }

    /// Grows the file of `toplevel`'s shm pool to `len` bytes (the new bytes are zero) and
    /// resizes the pool to match (`wl_shm_pool.resize`).
    pub fn grow_shm_pool(&mut self, toplevel: ClientToplevel, len: i32) -> Result<(), ClientError> {
        let buffer = self.shown_shm(toplevel)?;
        let file_len = u64::try_from(len)
            .map_err(|e| ClientError::Buffer(io::Error::new(ErrorKind::InvalidInput, e)))?;
        buffer.file.set_len(file_len).map_err(ClientError::Buffer)?;
        buffer.pool.resize(len);
        Ok(())
    }

    /// The shm buffer `toplevel` shows.
    fn shown_shm(&self, toplevel: ClientToplevel) -> Result<&ShmBuffer, ClientError> {
        self.events
            .toplevel(toplevel)
            .ok_or(ClientError::UnknownToplevel)?
            .buffer
            .as_ref()
            .ok_or(ClientError::UnknownBuffer)
    }

    /// True if `toplevel` has received a configure it has not acknowledged yet.
    pub fn is_configured(&self, toplevel: ClientToplevel) -> bool {
        self.events
            .toplevel(toplevel)
            .is_some_and(|t| t.configure.is_some())
    }

    /// Acknowledges the latest configure, then attaches a new all-zero shm buffer and
    /// commits.
    pub fn ack_configure_and_attach(
        &mut self,
        toplevel: ClientToplevel,
    ) -> Result<(), ClientError> {
        self.ack_configure_and_attach_shm(toplevel, ShmContents::Zero)
    }

    /// Acknowledges the latest configure, then attaches a new shm buffer holding
    /// `contents` and commits.
    pub fn ack_configure_and_attach_shm(
        &mut self,
        toplevel: ClientToplevel,
        contents: ShmContents,
    ) -> Result<(), ClientError> {
        let qh = self.queue.handle();
        let shm = self.events.shm()?;
        let id = self.events.next_shm_id();
        let t = self
            .events
            .toplevel_mut(toplevel)
            .ok_or(ClientError::UnknownToplevel)?;
        let buffer = ShmBuffer::new(&shm, &qh, contents, id)?;
        t.ack_and_commit(&buffer.buffer)?;
        if let Some(old) = t.buffer.replace(buffer) {
            old.destroy();
        }
        Ok(())
    }

    /// Acknowledges the latest configure, then attaches the created dmabuf `buffer` and
    /// commits.
    pub fn ack_configure_and_attach_buffer(
        &mut self,
        toplevel: ClientToplevel,
        buffer: ClientBuffer,
    ) -> Result<(), ClientError> {
        let wl_buffer = self.events.attached_dmabuf(buffer)?;
        self.events
            .toplevel_mut(toplevel)
            .ok_or(ClientError::UnknownToplevel)?
            .ack_and_commit(&wl_buffer)
    }

    /// Attaches the created dmabuf `buffer` again and commits, without a configure to
    /// acknowledge.
    pub fn attach_buffer(
        &mut self,
        toplevel: ClientToplevel,
        buffer: ClientBuffer,
    ) -> Result<(), ClientError> {
        let wl_buffer = self.events.attached_dmabuf(buffer)?;
        let t = self
            .events
            .toplevel(toplevel)
            .ok_or(ClientError::UnknownToplevel)?;
        commit_buffer(&t.surface, &wl_buffer);
        Ok(())
    }

    /// Requests a frame callback on `toplevel`'s surface, attaches the created dmabuf
    /// `buffer` again with `damage` (`[x, y, w, h]` in buffer coordinates) and commits, all
    /// in one commit: a video's frame.
    pub fn attach_buffer_for_frame(
        &mut self,
        toplevel: ClientToplevel,
        buffer: ClientBuffer,
        damage: [i32; 4],
    ) -> Result<(), ClientError> {
        let qh = self.queue.handle();
        let wl_buffer = self.events.attached_dmabuf(buffer)?;
        let t = self
            .events
            .toplevel(toplevel)
            .ok_or(ClientError::UnknownToplevel)?;
        let [x, y, w, h] = damage;
        t.surface.frame(&qh, FrameRequest(toplevel.0));
        t.surface.attach(Some(&wl_buffer), 0, 0);
        t.surface.damage_buffer(x, y, w, h);
        t.surface.commit();
        Ok(())
    }

    /// Sets the opaque region of `surface` (a toplevel's, a subsurface's, ...) to `add` minus
    /// each of `subtract` (`[x, y, w, h]` in surface coordinates); it applies with the
    /// surface's next commit.
    pub fn set_opaque_region(
        &mut self,
        surface: impl Into<ClientSurface>,
        add: [i32; 4],
        subtract: &[[i32; 4]],
    ) -> Result<(), ClientError> {
        let qh = self.queue.handle();
        let region = self.events.compositor()?.create_region(&qh, ());
        let [x, y, w, h] = add;
        region.add(x, y, w, h);
        for &[x, y, w, h] in subtract {
            region.subtract(x, y, w, h);
        }
        self.events
            .wl_surface(surface.into())?
            .set_opaque_region(Some(&region));
        region.destroy();
        Ok(())
    }

    /// Sets the input region of `surface` to `add` minus each of `subtract` (`[x, y, w, h]`
    /// in surface coordinates); it applies with the surface's next commit.
    pub fn set_input_region(
        &mut self,
        surface: impl Into<ClientSurface>,
        add: [i32; 4],
        subtract: &[[i32; 4]],
    ) -> Result<(), ClientError> {
        let qh = self.queue.handle();
        let region = self.events.compositor()?.create_region(&qh, ());
        let [x, y, w, h] = add;
        region.add(x, y, w, h);
        for &[x, y, w, h] in subtract {
            region.subtract(x, y, w, h);
        }
        self.events
            .wl_surface(surface.into())?
            .set_input_region(Some(&region));
        region.destroy();
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn attach_white_pixel(
        &mut self,
        top: ClientToplevel,
    ) -> Result<WlBuffer, ClientError> {
        let manager = self
            .events
            .single_pixel
            .as_ref()
            .ok_or(ClientError::MissingGlobal(
                "wp_single_pixel_buffer_manager_v1",
            ))?;
        let buffer = manager.create_u32_rgba_buffer(
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            &self.queue.handle(),
            (),
        );
        commit_buffer(self.events.wl_surface(top.into())?, &buffer);
        Ok(buffer)
    }

    /// Sets the buffer scale of `toplevel`'s surface; it applies with the next commit.
    pub fn set_buffer_scale(
        &mut self,
        toplevel: ClientToplevel,
        scale: i32,
    ) -> Result<(), ClientError> {
        self.events
            .toplevel(toplevel)
            .ok_or(ClientError::UnknownToplevel)?
            .surface
            .set_buffer_scale(scale);
        Ok(())
    }

    /// Sets the buffer transform of `toplevel`'s surface; it applies with the next commit.
    pub fn set_buffer_transform(
        &mut self,
        toplevel: ClientToplevel,
        transform: wl_output::Transform,
    ) -> Result<(), ClientError> {
        self.events
            .toplevel(toplevel)
            .ok_or(ClientError::UnknownToplevel)?
            .surface
            .set_buffer_transform(transform);
        Ok(())
    }

    /// Asks for `toplevel` to be fullscreen (on any output).
    pub fn set_fullscreen(&mut self, toplevel: ClientToplevel) -> Result<(), ClientError> {
        self.xdg_toplevel(toplevel)?.set_fullscreen(None);
        Ok(())
    }

    /// Asks for `toplevel` to be fullscreen on the output named `name` (`wl_output.name`):
    /// the one bound last of that name (an output made anew keeps its name; J-2116).
    pub fn set_fullscreen_on(
        &mut self,
        toplevel: ClientToplevel,
        name: &str,
    ) -> Result<(), ClientError> {
        let output = self.events.output_named(name)?;
        self.xdg_toplevel(toplevel)?.set_fullscreen(Some(&output));
        Ok(())
    }

    /// Asks for `toplevel` to stop being fullscreen.
    pub fn unset_fullscreen(&mut self, toplevel: ClientToplevel) -> Result<(), ClientError> {
        self.xdg_toplevel(toplevel)?.unset_fullscreen();
        Ok(())
    }

    /// Asks for `toplevel` to be maximized.
    pub fn set_maximized(&mut self, toplevel: ClientToplevel) -> Result<(), ClientError> {
        self.xdg_toplevel(toplevel)?.set_maximized();
        Ok(())
    }

    /// Asks for `toplevel` to stop being maximized.
    pub fn unset_maximized(&mut self, toplevel: ClientToplevel) -> Result<(), ClientError> {
        self.xdg_toplevel(toplevel)?.unset_maximized();
        Ok(())
    }

    /// Sets `toplevel`'s window geometry (`[x, y, w, h]` in its surface coordinates), as a
    /// client that draws its own shadows does; it applies with the next commit.
    pub fn set_window_geometry(
        &mut self,
        toplevel: ClientToplevel,
        rect: [i32; 4],
    ) -> Result<(), ClientError> {
        let t = self
            .events
            .toplevel(toplevel)
            .ok_or(ClientError::UnknownToplevel)?;
        let role = t.role.as_ref().ok_or(ClientError::UnknownToplevel)?;
        let [x, y, w, h] = rect;
        role.xdg_surface.set_window_geometry(x, y, w, h);
        Ok(())
    }

    /// Makes `toplevel` a dialog of `parent`.
    pub fn set_parent(
        &mut self,
        toplevel: ClientToplevel,
        parent: ClientToplevel,
    ) -> Result<(), ClientError> {
        let parent = self.xdg_toplevel(parent)?.clone();
        self.xdg_toplevel(toplevel)?.set_parent(Some(&parent));
        Ok(())
    }

    /// Sets `toplevel`'s title (applied on its next commit).
    pub fn set_title(&mut self, toplevel: ClientToplevel, title: &str) -> Result<(), ClientError> {
        self.xdg_toplevel(toplevel)?.set_title(title.into());
        Ok(())
    }

    /// Sets `toplevel`'s app_id (applied on its next commit).
    pub fn set_app_id(
        &mut self,
        toplevel: ClientToplevel,
        app_id: &str,
    ) -> Result<(), ClientError> {
        self.xdg_toplevel(toplevel)?.set_app_id(app_id.into());
        Ok(())
    }

    fn xdg_toplevel(&self, toplevel: ClientToplevel) -> Result<&XdgToplevel, ClientError> {
        let t = self
            .events
            .toplevel(toplevel)
            .ok_or(ClientError::UnknownToplevel)?;
        let role = t.role.as_ref().ok_or(ClientError::UnknownToplevel)?;
        Ok(&role.xdg_toplevel)
    }

    /// Commits `toplevel` without a buffer, which unmaps it.
    pub fn unmap(&mut self, toplevel: ClientToplevel) -> Result<(), ClientError> {
        let t = self
            .events
            .toplevel(toplevel)
            .ok_or(ClientError::UnknownToplevel)?;
        t.surface.attach(None, 0, 0);
        t.surface.commit();
        Ok(())
    }

    /// Creates a dmabuf buffer whose single plane is `plane` (any fd: the compositor's
    /// import check decides whether it is accepted): 64x48 XRGB8888 LINEAR.
    pub fn create_dmabuf(
        &mut self,
        plane: OwnedFd,
        how: DmabufCreate,
    ) -> Result<ClientBuffer, ClientError> {
        self.create_dmabuf_with(
            DmabufSpec {
                width: BUFFER_WIDTH,
                height: BUFFER_HEIGHT,
                fourcc: Fourcc::Xrgb8888 as u32,
                modifier: 0,
                planes: vec![DmabufSpecPlane {
                    fd: plane,
                    offset: 0,
                    stride: STRIDE.unsigned_abs(),
                }],
            },
            how,
        )
    }

    /// Creates the dmabuf buffer of `spec`.
    pub fn create_dmabuf_with(
        &mut self,
        spec: DmabufSpec,
        how: DmabufCreate,
    ) -> Result<ClientBuffer, ClientError> {
        let qh = self.queue.handle();
        let dmabuf = self
            .events
            .dmabuf
            .clone()
            .ok_or(ClientError::MissingGlobal("zwp_linux_dmabuf_v1 v4"))?;
        let key = self.events.dmabufs.len();
        let params = dmabuf.create_params(&qh, key);
        let (hi, lo) = ((spec.modifier >> 32) as u32, spec.modifier as u32);
        for (index, plane) in (0u32..).zip(&spec.planes) {
            params.add(plane.fd.as_fd(), index, plane.offset, plane.stride, hi, lo);
        }
        let flags = zwp_linux_buffer_params_v1::Flags::empty();
        let (w, h, format) = (spec.width, spec.height, spec.fourcc);
        let state = match how {
            DmabufCreate::Immediate | DmabufCreate::ImmediateDiscardingParams => {
                let buffer = params.create_immed(w, h, format, flags, &qh, ImmedDmabuf(key));
                if how == DmabufCreate::ImmediateDiscardingParams {
                    params.destroy();
                }
                DmabufCreation::Created(buffer)
            }
            DmabufCreate::Async => {
                params.create(w, h, format, flags);
                DmabufCreation::Pending
            }
        };
        self.events.dmabufs.push(ClientDmabuf {
            state,
            _planes: spec.planes.into_iter().map(|p| p.fd).collect(),
            released: false,
            releases: 0,
        });
        Ok(ClientBuffer(key))
    }

    /// True once the compositor released `buffer` (`wl_buffer.release`) since it was last
    /// attached, for a dmabuf created at once ([`DmabufCreate::Immediate`] and
    /// [`DmabufCreate::ImmediateDiscardingParams`]).
    pub fn is_dmabuf_released(&self, buffer: ClientBuffer) -> bool {
        self.events
            .dmabufs
            .get(buffer.0)
            .is_some_and(|dmabuf| dmabuf.released)
    }

    /// How many `wl_buffer.release` events the created dmabuf `buffer` received in all, for
    /// a dmabuf created at once.
    pub fn dmabuf_releases(&self, buffer: ClientBuffer) -> usize {
        self.events
            .dmabufs
            .get(buffer.0)
            .map_or(0, |dmabuf| dmabuf.releases)
    }

    /// Destroys the wl_buffer of the created dmabuf `buffer` (`wl_buffer.destroy`), as a
    /// client does with a buffer it will not attach again; its planes' fds stay the
    /// client's.
    pub fn destroy_dmabuf(&mut self, buffer: ClientBuffer) -> Result<(), ClientError> {
        match self.events.dmabufs.get(buffer.0).map(|d| &d.state) {
            Some(DmabufCreation::Created(wl_buffer)) => {
                wl_buffer.destroy();
                Ok(())
            }
            _ => Err(ClientError::UnknownBuffer),
        }
    }

    /// Makes a `zwp_linux_buffer_params_v1` with each of `planes` added (the compositor keeps
    /// a dup of each) and never creates its buffer nor destroys it.
    pub fn add_dmabuf_planes(&mut self, planes: &[OwnedFd]) -> Result<(), ClientError> {
        let dmabuf = self
            .events
            .dmabuf
            .clone()
            .ok_or(ClientError::MissingGlobal("zwp_linux_dmabuf_v1 v4"))?;
        // No dmabuf has this key: the params never tell one.
        let params = dmabuf.create_params(&self.queue.handle(), usize::MAX);
        for (index, plane) in (0u32..).zip(planes) {
            params.add(plane.as_fd(), index, 0, STRIDE.unsigned_abs(), 0, 0);
        }
        Ok(())
    }

    /// Makes a wl_shm_pool of `size` bytes on `fd` (the compositor keeps a dup of it) and
    /// never makes a buffer of it nor destroys it.
    pub fn create_shm_pool(&mut self, fd: &OwnedFd, size: i32) -> Result<(), ClientError> {
        let _pool = self
            .events
            .shm()?
            .create_pool(fd.as_fd(), size, &self.queue.handle(), ());
        Ok(())
    }

    /// Makes a wl_shm_pool of `size` bytes on `fd` and asks to resize it to `new_size`
    /// (`wl_shm_pool.resize`), whatever the number, as a misbehaving client may; never makes
    /// a buffer of it nor destroys it.
    pub fn resize_new_shm_pool(
        &mut self,
        fd: &OwnedFd,
        size: i32,
        new_size: i32,
    ) -> Result<(), ClientError> {
        let pool = self
            .events
            .shm()?
            .create_pool(fd.as_fd(), size, &self.queue.handle(), ());
        pool.resize(new_size);
        Ok(())
    }

    /// Makes a wl_surface with no role and commits on it an shm buffer of a pool of its own,
    /// then destroys the buffer and the pool: the compositor goes on showing the buffer, and
    /// holding the pool's fd for it, while the surface lives.
    pub fn show_shm_and_destroy_it(&mut self) -> Result<(), ClientError> {
        let qh = self.queue.handle();
        let surface = self.events.compositor()?.create_surface(&qh, ());
        let id = self.events.next_shm_id();
        let buffer = ShmBuffer::new(&self.events.shm()?, &qh, ShmContents::Zero, id)?;
        commit_buffer(&surface, &buffer.buffer);
        buffer.destroy();
        Ok(())
    }

    /// Makes a wl_surface with no role and commits the created dmabuf `buffer` on it.
    pub fn show_on_a_new_surface(&mut self, buffer: ClientBuffer) -> Result<(), ClientError> {
        let qh = self.queue.handle();
        let surface = self.events.compositor()?.create_surface(&qh, ());
        commit_buffer(&surface, &self.events.attached_dmabuf(buffer)?);
        Ok(())
    }

    /// Makes a wl_surface with no role and attaches to it an shm buffer of a pool of its own,
    /// with no commit, then destroys the buffer and the pool: the surface's pending state
    /// goes on holding the buffer, and the pool's fd, while the surface lives.
    pub fn attach_shm_and_destroy_it(&mut self) -> Result<(), ClientError> {
        let qh = self.queue.handle();
        let surface = self.events.compositor()?.create_surface(&qh, ());
        let id = self.events.next_shm_id();
        let buffer = ShmBuffer::new(&self.events.shm()?, &qh, ShmContents::Zero, id)?;
        surface.attach(Some(&buffer.buffer), 0, 0);
        buffer.destroy();
        Ok(())
    }

    /// Makes a wl_surface with no role and attaches the created dmabuf `buffer` to it, with
    /// no commit.
    pub fn attach_on_a_new_surface(&mut self, buffer: ClientBuffer) -> Result<(), ClientError> {
        let qh = self.queue.handle();
        let surface = self.events.compositor()?.create_surface(&qh, ());
        surface.attach(Some(&self.events.attached_dmabuf(buffer)?), 0, 0);
        Ok(())
    }

    /// Makes a wl_surface with no role and a synchronized subsurface of it, and commits on
    /// the subsurface `n` shm buffers, each of a pool of its own that is destroyed with the
    /// buffer after the commit. The parent never commits, so the `n` states wait, holding
    /// the pools' fds, while the subsurface lives.
    pub fn queue_shm_on_a_sync_subsurface_and_destroy_it(
        &mut self,
        n: usize,
    ) -> Result<(), ClientError> {
        let qh = self.queue.handle();
        let compositor = self.events.compositor()?;
        let subcompositor = self
            .events
            .subcompositor
            .clone()
            .ok_or(ClientError::MissingGlobal("wl_subcompositor"))?;
        let parent = compositor.create_surface(&qh, ());
        let surface = compositor.create_surface(&qh, ());
        let role = subcompositor.get_subsurface(&surface, &parent, &qh, ());
        role.set_sync();
        for _ in 0..n {
            let id = self.events.next_shm_id();
            let buffer = ShmBuffer::new(&self.events.shm()?, &qh, ShmContents::Zero, id)?;
            commit_buffer(&surface, &buffer.buffer);
            buffer.destroy();
        }
        Ok(())
    }

    /// Closes the client's own fds of `buffer`'s planes, as a client that lets go of them
    /// right after `create_immed` (the compositor holds the dups the protocol sent).
    pub fn close_dmabuf_fds(&mut self, buffer: ClientBuffer) {
        if let Some(dmabuf) = self.events.dmabufs.get_mut(buffer.0) {
            dmabuf._planes.clear();
        }
    }

    /// Where the creation of `buffer` stands.
    pub fn buffer_state(&self, buffer: ClientBuffer) -> Option<BufferState> {
        Some(match self.events.dmabufs.get(buffer.0)?.state {
            DmabufCreation::Pending => BufferState::Pending,
            DmabufCreation::Created(_) => BufferState::Created,
            DmabufCreation::Failed => BufferState::Failed,
        })
    }

    /// The highest advertised version of global `interface`.
    pub fn global_version(&self, interface: &str) -> Option<u32> {
        self.events
            .globals
            .iter()
            .filter(|(name, _)| name == interface)
            .map(|&(_, version)| version)
            .max()
    }

    /// How many globals of `interface` the compositor announced so far (a global removed
    /// and made again counts twice).
    pub fn announced_globals(&self, interface: &str) -> usize {
        self.events
            .globals
            .iter()
            .filter(|(name, _)| name == interface)
            .count()
    }

    /// The capabilities of the bound wl_seat, once received.
    pub fn seat_capabilities(&self) -> Option<u32> {
        self.events.seat_capabilities
    }

    /// Gets the wl_data_device of the seat, as clipboard-aware clients do at start-up.
    pub fn create_data_device(&mut self) -> Result<(), ClientError> {
        let manager = self
            .events
            .data_device_manager
            .clone()
            .ok_or(ClientError::MissingGlobal("wl_data_device_manager"))?;
        let seat = self
            .events
            .seat
            .clone()
            .ok_or(ClientError::MissingGlobal("wl_seat"))?;
        let device = manager.get_data_device(&seat, &self.queue.handle(), ());
        self.events.keep_data_device(device);
        Ok(())
    }

    /// Asks for the default dmabuf feedback; [`Self::dmabuf_feedback`] has it once it is done.
    pub fn request_dmabuf_feedback(&mut self) -> Result<(), ClientError> {
        let dmabuf = self
            .events
            .dmabuf
            .clone()
            .ok_or(ClientError::MissingGlobal("zwp_linux_dmabuf_v1 v4"))?;
        dmabuf.get_default_feedback(&self.queue.handle(), ());
        Ok(())
    }

    /// The last complete default dmabuf feedback.
    pub fn dmabuf_feedback(&self) -> Option<&DmabufFeedbackReport> {
        self.events.feedback.done.as_ref()
    }

    /// Asks for the dmabuf feedback of `surface` (a toplevel's, a subsurface, ...), once
    /// more if asked before; [`Self::surface_dmabuf_feedback`] has it once it is done, and
    /// each one sent after to any of its feedback objects.
    pub fn request_surface_dmabuf_feedback(
        &mut self,
        surface: impl Into<ClientSurface>,
    ) -> Result<(), ClientError> {
        let dmabuf = self
            .events
            .dmabuf
            .clone()
            .ok_or(ClientError::MissingGlobal("zwp_linux_dmabuf_v1 v4"))?;
        let surface = surface.into();
        let wl_surface = self.events.wl_surface(surface)?.clone();
        dmabuf.get_surface_feedback(&wl_surface, &self.queue.handle(), SurfaceFeedback(surface));
        Ok(())
    }

    /// The last complete dmabuf feedback of `surface`.
    pub fn surface_dmabuf_feedback(
        &self,
        surface: impl Into<ClientSurface>,
    ) -> Option<&DmabufFeedbackReport> {
        self.events
            .surface_feedback_of(surface.into())?
            .done
            .as_ref()
    }

    /// How many dmabuf feedbacks of `surface` were done so far.
    pub fn surface_dmabuf_feedbacks(&self, surface: impl Into<ClientSurface>) -> usize {
        self.events
            .surface_feedback_of(surface.into())
            .map_or(0, |f| f.dones)
    }

    /// Destroys the xdg_toplevel and xdg_surface (and its decoration first) but keeps the
    /// wl_surface and its buffer.
    pub fn destroy_role(&mut self, toplevel: ClientToplevel) -> Result<(), ClientError> {
        let _had = self.events.decorations.destroy_xdg(toplevel);
        let t = self
            .events
            .toplevel_mut(toplevel)
            .ok_or(ClientError::UnknownToplevel)?;
        if let Some(role) = t.role.take() {
            role.xdg_toplevel.destroy();
            role.xdg_surface.destroy();
        }
        t.configure = None;
        Ok(())
    }

    /// Destroys the toplevel together with its surface and buffer.
    pub fn destroy_toplevel(&mut self, toplevel: ClientToplevel) -> Result<(), ClientError> {
        self.destroy_role(toplevel)?;
        let t = self
            .events
            .toplevels
            .get_mut(toplevel.0)
            .and_then(Option::take)
            .ok_or(ClientError::UnknownToplevel)?;
        self.events.entered.retain(|(s, _)| *s != t.surface);
        let _had = self.events.decorations.release_kde(toplevel);
        t.surface.destroy();
        for buffer in t.buffer.into_iter().chain(t.replaced) {
            buffer.destroy();
        }
        Ok(())
    }

    /// Asks the compositor for a reply once it has processed every earlier request.
    pub(crate) fn sync(&mut self) -> u64 {
        self.events.syncs_sent += 1;
        let token = self.events.syncs_sent;
        self.display.sync(&self.queue.handle(), token);
        token
    }

    pub(crate) fn is_synced(&self, token: u64) -> bool {
        self.events.syncs_done >= token
    }

    pub(crate) fn has_globals(&self) -> bool {
        self.events.compositor.is_some()
            && self.events.shm.is_some()
            && self.events.wm_base.is_some()
    }

    pub(crate) fn flush(&self) -> Result<(), ClientError> {
        Ok(self.queue.flush()?)
    }

    /// Reads whatever the compositor has sent and dispatches it. Returns the number of events.
    pub(crate) fn read_and_dispatch(&mut self) -> Result<usize, ClientError> {
        if let Some(guard) = self.queue.prepare_read() {
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(e)) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(self.queue.dispatch_pending(&mut self.events)?)
    }
}

impl Events {
    /// The bound wl_output named `name` (`wl_output.name`): the one bound last of that name
    /// (an output made anew keeps its name; J-2116).
    fn output_named(&self, name: &str) -> Result<WlOutput, ClientError> {
        self.outputs
            .iter()
            .rev()
            .find(|bound| bound.name.as_deref() == Some(name))
            .map(|bound| bound.output.clone())
            .ok_or(ClientError::UnknownOutput)
    }

    fn next_shm_id(&mut self) -> ShmBufferId {
        self.shm_buffers += 1;
        ShmBufferId(self.shm_buffers)
    }

    fn compositor(&self) -> Result<WlCompositor, ClientError> {
        self.compositor
            .clone()
            .ok_or(ClientError::MissingGlobal("wl_compositor"))
    }

    fn shm(&self) -> Result<WlShm, ClientError> {
        self.shm.clone().ok_or(ClientError::MissingGlobal("wl_shm"))
    }

    fn wm_base(&self) -> Result<XdgWmBase, ClientError> {
        self.wm_base
            .clone()
            .ok_or(ClientError::MissingGlobal("xdg_wm_base"))
    }

    /// The `wl_buffer` of `buffer`, about to be attached: not released since.
    fn attached_dmabuf(&mut self, buffer: ClientBuffer) -> Result<WlBuffer, ClientError> {
        let wl_buffer = self.created_dmabuf(buffer)?;
        if let Some(dmabuf) = self.dmabufs.get_mut(buffer.0) {
            dmabuf.released = false;
        }
        Ok(wl_buffer)
    }

    pub(super) fn created_dmabuf(&self, buffer: ClientBuffer) -> Result<WlBuffer, ClientError> {
        match self.dmabufs.get(buffer.0) {
            Some(ClientDmabuf {
                state: DmabufCreation::Created(wl_buffer),
                ..
            }) => Ok(wl_buffer.clone()),
            _ => Err(ClientError::UnknownBuffer),
        }
    }

    fn toplevel(&self, toplevel: ClientToplevel) -> Option<&Toplevel> {
        self.toplevels.get(toplevel.0)?.as_ref()
    }

    fn toplevel_mut(&mut self, toplevel: ClientToplevel) -> Option<&mut Toplevel> {
        self.toplevels.get_mut(toplevel.0)?.as_mut()
    }

    /// The scale of each output `surface` is on; 1 for an output that has not sent one
    /// (the protocol's default).
    fn entered_output_scales(&self, surface: &WlSurface) -> Vec<i32> {
        self.entered_outputs(surface)
            .map(|bound| bound.and_then(|b| b.scale).unwrap_or(1))
            .collect()
    }

    /// The name of each output `surface` is on, sorted; empty for one without a name.
    fn entered_output_names(&self, surface: &WlSurface) -> Vec<String> {
        let mut names: Vec<String> = self
            .entered_outputs(surface)
            .map(|bound| bound.and_then(|b| b.name.clone()).unwrap_or_default())
            .collect();
        names.sort();
        names
    }

    /// The bound outputs `surface` is on, in the order it entered them.
    fn entered_outputs<'a>(
        &'a self,
        surface: &'a WlSurface,
    ) -> impl Iterator<Item = Option<&'a BoundOutput>> + 'a {
        self.entered
            .iter()
            .filter(move |(s, _)| s == surface)
            .map(|(_, output)| self.outputs.iter().find(|b| b.output == *output))
    }
}

impl Toplevel {
    /// Acknowledges the latest configure and commits `buffer` with full damage.
    fn ack_and_commit(&mut self, buffer: &WlBuffer) -> Result<(), ClientError> {
        let role = self.role.as_ref().ok_or(ClientError::UnknownToplevel)?;
        let serial = self.configure.take().ok_or(ClientError::NotConfigured)?;
        role.xdg_surface.ack_configure(serial);
        commit_buffer(&self.surface, buffer);
        Ok(())
    }
}

/// Attaches `buffer` to `surface` and commits it with full damage.
fn commit_buffer(surface: &WlSurface, buffer: &WlBuffer) {
    surface.attach(Some(buffer), 0, 0);
    surface.damage(0, 0, BUFFER_WIDTH, BUFFER_HEIGHT);
    surface.commit();
}

impl ShmBuffer {
    fn new(
        shm: &WlShm,
        qh: &QueueHandle<Events>,
        contents: ShmContents,
        id: ShmBufferId,
    ) -> Result<Self, ClientError> {
        let too_large = || {
            ClientError::Buffer(io::Error::new(
                ErrorKind::InvalidInput,
                "the shm pool would exceed i32::MAX bytes",
            ))
        };
        let (width, height, offset, stride) = match contents {
            ShmContents::Zero => (BUFFER_WIDTH, BUFFER_HEIGHT, 0, STRIDE),
            ShmContents::Pattern | ShmContents::PatternIn(_) => {
                (BUFFER_WIDTH, BUFFER_HEIGHT, PATTERN_OFFSET, PATTERN_STRIDE)
            }
            ShmContents::Sparse {
                width,
                height,
                stride,
            } => (width, height, 0, stride),
            ShmContents::SparseAt {
                width,
                height,
                offset,
                stride,
            } => (width, height, offset, stride),
            ShmContents::SizedPattern { width, height }
            | ShmContents::White { width, height }
            | ShmContents::Checker { width, height } => (
                width,
                height,
                0,
                width.checked_mul(BYTES_PER_PIXEL).ok_or_else(too_large)?,
            ),
        };
        let size = stride
            .checked_mul(height)
            .and_then(|bytes| bytes.checked_add(offset))
            .ok_or_else(too_large)?;
        let file = memfd_create("kokewm-testkit-shm", MemfdFlags::CLOEXEC)
            .map(File::from)
            .map_err(|e| ClientError::Buffer(e.into()))?;
        file.set_len(size as u64).map_err(ClientError::Buffer)?;
        if matches!(
            contents,
            ShmContents::Pattern | ShmContents::PatternIn(_) | ShmContents::SizedPattern { .. }
        ) {
            let bytes: Vec<u8> = (0..size as usize).map(pattern_byte).collect();
            file.write_all_at(&bytes, 0).map_err(ClientError::Buffer)?;
        }
        if matches!(contents, ShmContents::White { .. }) {
            file.write_all_at(&vec![0xff; size as usize], 0)
                .map_err(ClientError::Buffer)?;
        }
        if let ShmContents::Checker { width, height } = contents {
            let bytes: Vec<u8> = (0..height)
                .flat_map(|y| (0..width).map(move |x| (x + y) % 2 == 0))
                .flat_map(|white| if white { [0xff; 4] } else { [0, 0, 0, 0xff] })
                .collect();
            file.write_all_at(&bytes, 0).map_err(ClientError::Buffer)?;
        }
        let pool = shm.create_pool(file.as_fd(), size, qh, ());
        let buffer = pool.create_buffer(
            offset,
            width,
            height,
            stride,
            match contents {
                ShmContents::PatternIn(format) => format,
                _ => wl_shm::Format::Argb8888,
            },
            qh,
            id,
        );
        Ok(Self {
            id,
            pool,
            buffer,
            file,
        })
    }

    /// Inverts every byte of the pool.
    fn invert(&self) -> io::Result<()> {
        let len = usize::try_from(self.file.metadata()?.len()).map_err(io::Error::other)?;
        let mut bytes = vec![0; len];
        self.file.read_exact_at(&mut bytes, 0)?;
        for b in &mut bytes {
            *b = !*b;
        }
        self.file.write_all_at(&bytes, 0)
    }

    fn destroy(self) {
        self.buffer.destroy();
        self.pool.destroy();
    }
}

impl Dispatch<WlRegistry, ()> for Events {
    fn event(
        events: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" => {
                events.compositor = Some(registry.bind(name, version.min(6), qh, ()));
            }
            "wl_subcompositor" => events.subcompositor = Some(registry.bind(name, 1, qh, ())),
            "wl_shm" => events.shm = Some(registry.bind(name, 1, qh, ())),
            #[cfg(test)]
            "wp_single_pixel_buffer_manager_v1" => {
                events.single_pixel = Some(registry.bind(name, 1, qh, ()));
            }
            "xdg_wm_base" => {
                events.wm_base = Some(registry.bind(name, version.min(3), qh, ()));
            }
            #[cfg(test)]
            "xdg_toplevel_icon_manager_v1" => {
                events.icon_manager = Some(registry.bind(name, 1, qh, ()));
            }
            // Keep serials and requests on the seat that owns our input devices.
            "wl_seat" if events.seat.is_none() => {
                events.seat = Some(registry.bind(name, version.min(events.seat_version), qh, ()))
            }
            "wl_data_device_manager" => {
                events.data_device_manager = Some(registry.bind(name, version.min(3), qh, ()));
            }
            "wp_cursor_shape_manager_v1" => {
                events
                    .cursor
                    .bound(registry.bind(name, version.min(2), qh, ()));
            }
            "wp_fractional_scale_manager_v1" => {
                events
                    .scales
                    .bound_fractional_manager(registry.bind(name, 1, qh, ()));
            }
            "wp_viewporter" => events
                .scales
                .bound_viewporter(registry.bind(name, 1, qh, ())),
            "zxdg_decoration_manager_v1" => {
                events.decorations.xdg_manager = Some(registry.bind(name, 1, qh, ()));
            }
            "org_kde_kwin_server_decoration_manager" => {
                events.decorations.kde_manager = Some(registry.bind(name, 1, qh, ()));
            }
            "zwp_pointer_constraints_v1" => {
                events.constraints.manager = Some(registry.bind(name, 1, qh, ()));
            }
            #[cfg(test)]
            "wp_pointer_warp_v1" => events.constraints.warp = Some(registry.bind(name, 1, qh, ())),
            "zwp_relative_pointer_manager_v1" => {
                events.constraints.relative_manager = Some(registry.bind(name, 1, qh, ()));
            }
            "zwp_keyboard_shortcuts_inhibit_manager_v1" => {
                events.inhibitors.manager = Some(registry.bind(name, 1, qh, ()));
            }
            "zwp_pointer_gestures_v1" => {
                events.gestures.manager = Some(registry.bind(name, version.min(3), qh, ()));
            }
            "ext_session_lock_manager_v1" => {
                events.lock.manager = Some(registry.bind(name, 1, qh, ()));
            }
            "zwlr_layer_shell_v1" => {
                events.layers.shell = Some(registry.bind(name, version.min(5), qh, ()));
            }
            "ext_idle_notifier_v1" => {
                events.idle.notifier = Some(registry.bind(name, version.min(2), qh, ()));
            }
            "zwp_idle_inhibit_manager_v1" => {
                events.idle.inhibit_manager = Some(registry.bind(name, 1, qh, ()));
            }
            "zwlr_output_power_manager_v1" => {
                events.output_powers.manager = Some(registry.bind(name, 1, qh, ()));
            }
            "wp_presentation" => {
                events.timing.presentation = Some(registry.bind(name, 1, qh, ()));
                events.timing.presentation_global = Some((registry.clone(), name, version));
            }
            "wp_fifo_manager_v1" => {
                events.timing.fifo_manager = Some(registry.bind(name, 1, qh, ()));
            }
            "wp_commit_timing_manager_v1" => {
                events.timing.commit_timing = Some(registry.bind(name, 1, qh, ()));
            }
            "wp_alpha_modifier_v1" => {
                events.alpha_modifiers.manager = Some(registry.bind(name, 1, qh, ()));
            }
            #[cfg(test)]
            "wp_tearing_control_manager_v1" => {
                events.tearing = Some(registry.bind(name, 1, qh, ()))
            }
            "wp_content_type_manager_v1" => {
                events.content_types.manager = Some(registry.bind(name, 1, qh, ()));
            }
            "wp_linux_drm_syncobj_manager_v1" => {
                events.syncobj.manager = Some(registry.bind(name, 1, qh, ()));
            }
            "zwp_text_input_manager_v3" => {
                events.text_inputs.manager = Some(registry.bind(name, 1, qh, ()));
            }
            "zwp_input_method_manager_v2" => {
                events.input_methods.manager = Some(registry.bind(name, 1, qh, ()));
            }
            "zwlr_virtual_pointer_manager_v1" => {
                events.virtual_pointer = Some(registry.bind(name, version.min(2), qh, ()));
            }
            "zwp_virtual_keyboard_manager_v1" => {
                events.virtual_keyboards.manager = Some(registry.bind(name, 1, qh, ()));
            }
            "ext_data_control_manager_v1" => {
                events.data_control.manager = Some(registry.bind(name, 1, qh, ()));
            }
            "zwp_primary_selection_device_manager_v1" => {
                events.primary.manager = Some(registry.bind(name, 1, qh, ()));
            }
            "xdg_activation_v1" => {
                events.activation.manager = Some(registry.bind(name, 1, qh, ()));
            }
            "wp_security_context_manager_v1" => {
                events.security_context_manager = Some(registry.bind(name, 1, qh, ()));
            }
            "zxdg_exporter_v1" => {
                events.foreign.exporter_v1 = Some(registry.bind(name, 1, qh, ()));
            }
            "zxdg_importer_v1" => {
                events.foreign.importer_v1 = Some(registry.bind(name, 1, qh, ()));
            }
            "zxdg_exporter_v2" => events.foreign.exporter = Some(registry.bind(name, 1, qh, ())),
            "zxdg_importer_v2" => events.foreign.importer = Some(registry.bind(name, 1, qh, ())),
            "zxdg_output_manager_v1" => {
                events.xdg_outputs.manager = Some(registry.bind(name, version.min(3), qh, ()));
            }
            "ext_foreign_toplevel_list_v1" => events.toplevel_list.announced(registry, name),
            "zwlr_output_manager_v1" => {
                events.output_management.announced(registry, name, version);
            }
            "zwlr_foreign_toplevel_manager_v1" => {
                events.taskbars.announced(registry, name, version);
            }
            "ext_workspace_manager_v1" => events.workspaces.announced(registry, name),
            "wp_color_manager_v1" => events.color.announced(registry, name, version),
            "wp_color_representation_manager_v1" => {
                events.representation.announced(registry, name, version);
            }
            "ext_output_image_capture_source_manager_v1" => {
                events.capture.output_sources = Some(registry.bind(name, 1, qh, ()));
            }
            "ext_foreign_toplevel_image_capture_source_manager_v1" => {
                events.capture.toplevel_sources = Some(registry.bind(name, 1, qh, ()));
            }
            "ext_image_copy_capture_manager_v1" => {
                events.capture.manager = Some(registry.bind(name, 1, qh, ()));
            }
            "zwp_linux_dmabuf_v1" if version >= 4 => {
                events.dmabuf = Some(registry.bind(name, 4, qh, ()));
            }
            "wl_output" if version >= 2 => {
                events.outputs.push(BoundOutput {
                    output: registry.bind(name, version.min(4), qh, ()),
                    scale: None,
                    name: None,
                    global: Some((registry.clone(), name, version)),
                });
            }
            _ => {}
        }
        events.globals.push((interface, version));
    }
}

impl Dispatch<WlOutput, ()> for Events {
    fn event(
        events: &mut Self,
        output: &WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let bound = events.outputs.iter_mut().find(|b| b.output == *output);
        match event {
            wl_output::Event::Scale { factor } => {
                events.output_scale = Some(factor);
                if let Some(bound) = bound {
                    bound.scale = Some(factor);
                }
            }
            wl_output::Event::Name { name } => {
                if let Some(bound) = bound {
                    bound.name = Some(name);
                }
            }
            wl_output::Event::Done => {
                if let Some(index) = events.outputs.iter().position(|b| b.output == *output) {
                    events.color_outputs.output_done(index);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlSurface, ()> for Events {
    fn event(
        events: &mut Self,
        surface: &WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_surface::Event::Enter { output } => {
                events.output_events += 1;
                let pair = (surface.clone(), output);
                if !events.entered.contains(&pair) {
                    events.entered.push(pair);
                }
            }
            wl_surface::Event::Leave { output } => {
                events.output_events += 1;
                events
                    .entered
                    .retain(|(s, o)| !(s == surface && *o == output));
            }
            wl_surface::Event::PreferredBufferScale { factor } => {
                events.scales.told_buffer_scale(surface, factor);
            }
            wl_surface::Event::PreferredBufferTransform {
                transform: WEnum::Value(transform),
            } => events.scales.told_buffer_transform(surface, transform),
            _ => {}
        }
    }
}

impl Dispatch<XdgWmBase, ()> for Events {
    fn event(
        _: &mut Self,
        wm_base: &XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, usize> for Events {
    fn event(
        events: &mut Self,
        _: &XdgSurface,
        event: xdg_surface::Event,
        key: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event
            && let Some(toplevel) = events.toplevel_mut(ClientToplevel(*key))
        {
            toplevel.configure = Some(serial);
            toplevel.last_configure = Some(toplevel.pending_configure);
            toplevel.activated = toplevel.pending_activated;
            toplevel.resizing = toplevel.pending_resizing;
            toplevel.tiled = toplevel.pending_tiled;
            assert!(
                toplevel.configures.len() < manage::MAX_CONFIGURES,
                "a test received a runaway number of configures"
            );
            toplevel
                .configures
                .push((serial, toplevel.pending_configure));
            toplevel.tiled_configures.push(toplevel.pending_tiled);
            let surface = toplevel.surface.clone();
            events.scales.configured(&surface);
        }
    }
}

impl Dispatch<XdgToplevel, usize> for Events {
    fn event(
        events: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        key: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let (width, height, states) = match event {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => (width, height, states),
            xdg_toplevel::Event::Close => {
                if let Some(toplevel) = events.toplevel_mut(ClientToplevel(*key)) {
                    toplevel.close_requested = true;
                }
                return;
            }
            _ => return,
        };
        let has = |state: xdg_toplevel::State| {
            states
                .as_chunks::<4>()
                .0
                .iter()
                .any(|s| u32::from_ne_bytes(*s) == state as u32)
        };
        if let Some(toplevel) = events.toplevel_mut(ClientToplevel(*key)) {
            toplevel.pending_configure = ToplevelConfigure {
                size: (width, height),
                fullscreen: has(xdg_toplevel::State::Fullscreen),
                maximized: has(xdg_toplevel::State::Maximized),
            };
            toplevel.pending_activated = has(xdg_toplevel::State::Activated);
            toplevel.pending_resizing = has(xdg_toplevel::State::Resizing);
            toplevel.pending_tiled = [
                has(xdg_toplevel::State::TiledLeft),
                has(xdg_toplevel::State::TiledRight),
                has(xdg_toplevel::State::TiledTop),
                has(xdg_toplevel::State::TiledBottom),
            ];
        }
    }
}

impl Dispatch<WlCallback, FrameRequest> for Events {
    fn event(
        events: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        request: &FrameRequest,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event
            && let Some(toplevel) = events.toplevel_mut(ClientToplevel(request.0))
        {
            toplevel.frames_done += 1;
        }
    }
}

impl Dispatch<WlCallback, SubsurfaceFrameRequest> for Events {
    fn event(
        events: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        request: &SubsurfaceFrameRequest,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event
            && let Some(subsurface) = events.subsurfaces.get_mut(request.0)
        {
            subsurface.frames_done += 1;
        }
    }
}

impl Dispatch<WlBuffer, ShmBufferId> for Events {
    fn event(
        events: &mut Self,
        _: &WlBuffer,
        event: wl_buffer::Event,
        id: &ShmBufferId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event
            && !events.released_shm.contains(id)
        {
            events.released_shm.push(*id);
        }
    }
}

impl Dispatch<WlBuffer, ImmedDmabuf> for Events {
    fn event(
        events: &mut Self,
        _: &WlBuffer,
        event: wl_buffer::Event,
        key: &ImmedDmabuf,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event
            && let Some(dmabuf) = events.dmabufs.get_mut(key.0)
        {
            dmabuf.released = true;
            dmabuf.releases += 1;
        }
    }
}

impl Dispatch<WlCallback, u64> for Events {
    fn event(
        events: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        token: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            events.syncs_done = events.syncs_done.max(*token);
        }
    }
}

impl Dispatch<ZwpLinuxBufferParamsV1, usize> for Events {
    fn event(
        events: &mut Self,
        params: &ZwpLinuxBufferParamsV1,
        event: zwp_linux_buffer_params_v1::Event,
        key: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let state = match event {
            zwp_linux_buffer_params_v1::Event::Created { buffer } => {
                DmabufCreation::Created(buffer)
            }
            zwp_linux_buffer_params_v1::Event::Failed => DmabufCreation::Failed,
            _ => return,
        };
        params.destroy();
        if let Some(dmabuf) = events.dmabufs.get_mut(*key) {
            dmabuf.state = state;
        }
    }

    event_created_child!(Events, ZwpLinuxBufferParamsV1, [
        zwp_linux_buffer_params_v1::EVT_CREATED_OPCODE => (WlBuffer, ()),
    ]);
}

impl Dispatch<ZwpLinuxDmabufFeedbackV1, ()> for Events {
    fn event(
        events: &mut Self,
        _: &ZwpLinuxDmabufFeedbackV1,
        event: zwp_linux_dmabuf_feedback_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        events.feedback.receive(event);
    }
}

impl Dispatch<ZwpLinuxDmabufFeedbackV1, SurfaceFeedback> for Events {
    fn event(
        events: &mut Self,
        _: &ZwpLinuxDmabufFeedbackV1,
        event: zwp_linux_dmabuf_feedback_v1::Event,
        surface: &SurfaceFeedback,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let at = match events
            .surface_feedback
            .iter()
            .position(|(s, _)| *s == surface.0)
        {
            Some(at) => at,
            None => {
                events
                    .surface_feedback
                    .push((surface.0, FeedbackCollector::default()));
                events.surface_feedback.len() - 1
            }
        };
        events.surface_feedback[at].1.receive(event);
    }
}

impl Events {
    /// The dmabuf feedback collected for `surface`, if it was asked for.
    fn surface_feedback_of(&self, surface: ClientSurface) -> Option<&FeedbackCollector> {
        self.surface_feedback
            .iter()
            .find(|(s, _)| *s == surface)
            .map(|(_, f)| f)
    }
}

impl FeedbackCollector {
    fn receive(&mut self, event: zwp_linux_dmabuf_feedback_v1::Event) {
        use zwp_linux_dmabuf_feedback_v1::Event;
        match event {
            Event::FormatTable { fd, size } => self.table = read_format_table(fd, size),
            Event::MainDevice { device } => self.received.main_device = dev_t(&device),
            Event::TrancheTargetDevice { device } => self.tranche.target_device = dev_t(&device),
            Event::TrancheFlags { flags } => {
                let bits = match flags {
                    WEnum::Value(f) => f.bits(),
                    WEnum::Unknown(bits) => bits,
                };
                let scanout = zwp_linux_dmabuf_feedback_v1::TrancheFlags::Scanout.bits();
                self.tranche.scanout = bits & scanout != 0;
            }
            Event::TrancheFormats { indices } => {
                let table = &self.table;
                self.tranche.formats.extend(
                    indices
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|&i| table[usize::from(u16::from_ne_bytes(i))]),
                );
            }
            Event::TrancheDone => {
                let tranche = std::mem::take(&mut self.tranche);
                self.received.tranches.push(tranche);
            }
            Event::Done => {
                self.done = Some(std::mem::take(&mut self.received));
                self.dones += 1;
            }
            _ => {}
        }
    }
}

/// Reads the (fourcc, modifier) entries of a feedback format table (16 bytes each).
fn read_format_table(fd: OwnedFd, size: u32) -> Vec<(u32, u64)> {
    let mut bytes = vec![0; size as usize];
    File::from(fd)
        .read_exact_at(&mut bytes, 0)
        .expect("the compositor sent a readable format table");
    bytes
        .as_chunks::<16>()
        .0
        .iter()
        .map(|entry| {
            let (format, _) = entry.split_first_chunk::<4>().expect("16 > 4");
            let (_, modifier) = entry.split_last_chunk::<8>().expect("16 > 8");
            (u32::from_ne_bytes(*format), u64::from_ne_bytes(*modifier))
        })
        .collect()
}

/// A `dev_t` sent as a byte array.
fn dev_t(bytes: &[u8]) -> u64 {
    u64::from_ne_bytes(bytes.try_into().expect("a dev_t is 8 bytes on Linux"))
}

#[cfg(test)]
impl Dispatch<XdgToplevelIconManagerV1, ()> for Events {
    fn event(
        events: &mut Self,
        _: &XdgToplevelIconManagerV1,
        event: xdg_toplevel_icon_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel_icon_manager_v1::Event::IconSize { size } = event {
            events.icon_sizes.push(size);
        }
    }
}

#[cfg(test)]
delegate_noop!(Events: ignore XdgToplevelIconV1);
delegate_noop!(Events: ignore WlCompositor);
delegate_noop!(Events: ignore WlDataDeviceManager);
delegate_noop!(Events: ignore ZwpLinuxDmabufV1);
delegate_noop!(Events: ignore WlSubcompositor);
delegate_noop!(Events: ignore WlSubsurface);
delegate_noop!(Events: ignore WlRegion);
delegate_noop!(Events: ignore WlShm);
delegate_noop!(Events: ignore WlShmPool);
delegate_noop!(Events: ignore WlBuffer);
#[cfg(test)]
delegate_noop!(Events: ignore WpSinglePixelBufferManagerV1);

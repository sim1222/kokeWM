// SPDX-License-Identifier: GPL-3.0-or-later
//! Capture for clients that hold the capture cap. Smithay serves ext-image-capture-source
//! and ext-image-copy-capture (m3-plan C1–C4, ADR-010). This module answers its handlers
//! and serves wlr-screencopy (`screencopy`). Both use the same capture engine (`crate::capture`).
//!
//! - A screencopy frame reserves a session slot until it ends. It offers one XRGB8888 shm
//!   buffer for an output or a region (a v3 one of a whole output, a dmabuf too) and rides
//!   the output's frame once the client asks to copy. Damage requests follow the manager's
//!   last successful copy of that output.
//! - A source is keyed when it is made ([`SourceKey`]): an output that shows windows by its
//!   `OutputId`, a toplevel by its `ExportId`. A source without a key (an output of no
//!   table, a toplevel already gone) makes a stopped session.
//! - The buffers: an output's mode (its framebuffer's size, before the transform); what a
//!   toplevel's capture shows (`area`: its window's geometry, and under `[capture]
//!   window_decoration = "frame"` the band of the frame kokeWM decorates it with; judgment-log
//!   144.3) at its output's scale when the session started (fixed for the session's life);
//!   the cursor's image at the source's scale. The shm formats are the four 8-bit ones
//!   ([`SHM_FORMATS`]); the dmabufs, those of them the renderer draws, with its render node
//!   ([`State::offer_capture_dmabuf`]).
//! - Sessions follow their sources once per loop iteration ([`State::follow_capture_sources`]):
//!   one whose source is gone stops (Smithay fails its frame as `stopped`), one whose buffer
//!   size changed is told the new constraints; a cursor session is told where the cursor's
//!   hotspot is on its source (a toplevel's: from the corner of what its capture shows, the
//!   frame's under `[capture] window_decoration = "frame"` for a window kokeWM decorates,
//!   else the geometry's; judgment-log 144.2, 144.3) and in its image.
//! - Every session's frames go through a [`CopySink`]: a frame of a buffer that is not the
//!   source's size, or of another format, fails (`buffer_constraints`). A frame into a
//!   client's dmabuf first waits in the loop until the buffer's pending readers and writers
//!   are done (`dest_wait`; ADR-010 decision 11 as amended by CP-M3-1b's E1-01): the
//!   renderer then writes it without waiting for them on the GPU. One whose buffer the
//!   frame that carries it also shows (a window's) fails (`buffer_constraints`) alone
//!   (E1-02). An output's frames ride the output's next frame ([`State::capture_plan`],
//!   which the output's scene carries; ADR-010 decision 2), or, when no frame of the output
//!   comes, an encode of its scene as it is (decision 3). A toplevel's frames and the
//!   cursor's own image are drawn on offscreens of their own ([`State::offscreen_captures`],
//!   which the runtime draws: decision 5); a share of a window's frame asks for the frame
//!   ([`State::capture_frame`]), which the runtime dresses in pieces of the share's own
//!   (`app::ui::paint::captures`). The first frame of a session is drawn at once, a
//!   later one once something changed since the session's previous frame. A frame is
//!   delivered once its GPU work completed (its shm buffer then written), with what changed
//!   since the session's previous frame, the source's transform when it was drawn and the
//!   time it was drawn. The device's loss fails the frames drawn on it (`unknown`; ADR-010
//!   decision 14).
//! - While a window is captured and no output shows it, its frame callbacks come at the
//!   capture's interval (`app::frame_callbacks`; decision 6). Which toplevels the sessions
//!   and the casts capture, at which scales, is counted as they come and go (`captured`;
//!   G1c-rt-a-1): a commit's route and the shares of windows' frames walk no session.
//! - A capture of a source that shows HDR (an HDR output's scene, a window's layer) is
//!   clipped to SDR white as in M3, or, while the source shows an HDR window and for a second
//!   after, tone mapped toward it (`tone`; m5b-plan 4.11, ADR-029 decision 25). A sink whose
//!   tone changed draws its next frame whole.
//! - Each session's start and end are an INFO line, and `kokectl debug capture` lists the
//!   sessions ([`State::capture_sessions`]), with their clients' pids and executables,
//!   never a title (m3-plan C4).
//! - kokeWM holds at most [`SESSIONS_PER_CLIENT`] sessions of one client (its cursor
//!   sessions included) and [`SESSIONS`] of all ([`SessionCaps`]; G1c-rt-a-1): the main
//!   loop walks them every iteration. A session past either is stopped at once (Smithay stops
//!   one kokeWM does not hold, as one of a source without a key), and a WARN tells it once
//!   for its client's connection. One pass over the offscreen captures asks the scheduler
//!   for the due sinks once.
//! - While anything captures, every output shows the capture indicator's badge on its
//!   scanout alone (`indicator`; m6-plan 4.6).
//! - While a share of a window lives (a cast of it, an image-copy session of it that is not a
//!   cursor's) the window wears its decoration's Captured look, from a second after the share
//!   started until three seconds after its last share ended (`shared`; judgment-log 144.5):
//!   [`State::follow_shared_windows`] tells the turns, which the app's refresh sets on the
//!   decorations like `moving`; kokeWM never tells the policy which window.
//! - While the decoration of a window whose frame is shared moves (a spring, a hover, its
//!   Captured look turning), the window's shares draw their next frame at each capture interval
//!   and once when it came to rest, though no client commits and no output draws the window
//!   (`motion`; judgment-log 144.7): [`State::follow_frame_motion`] tells that window's shares
//!   alone.
//! - From the request to lock the session until the unlock, a window's captures show black in
//!   its place, and nothing drawn before the lock is delivered (`withheld`; ADR-010 decision
//!   20).
//! - What a `[[capture.hide]]` rule matches (`hidden`; ADR-045) is black in the captures it is
//!   hidden from: a window's own, and an output's, which then rides on another draw of the
//!   output's scene (`redacted`).

mod area;
mod captured;
mod copy_sink;
mod dest_wait;
mod drawn_names;
mod hidden;
mod indicator;
mod motion;
mod offscreen;
pub(in crate::app) mod redacted;
mod screencopy;
mod session_log;
mod shared;
#[cfg(all(test, feature = "testkit"))]
mod tests;
mod tone;
mod withheld;

pub(in crate::app) use drawn_names::names_shown;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Duration;

use koke_color::AdaptKind;
use koke_geom::{Framebuffer, GlobalLogical, Rect, Scale120, Size};
use koke_resource::census::Census;
use koke_time::{Clock as _, MonoTime};
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::format::FormatSet;
use smithay::backend::allocator::{Buffer as _, Fourcc, Modifier};
use smithay::backend::drm::DrmNode;
use smithay::backend::renderer::{BufferType, buffer_type};
use smithay::output::Output;
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_pointer::WlPointer;
use smithay::reexports::wayland_server::protocol::wl_shm;
use smithay::reexports::wayland_server::{Client, DisplayHandle};
use smithay::utils::user_data::UserDataMap;
use smithay::utils::{Buffer as BufferCoords, Point as SmithayPoint, Size as SmithaySize};
use smithay::wayland::dmabuf::get_dmabuf;
use smithay::wayland::foreign_toplevel_list::ForeignToplevelHandle;
use smithay::wayland::image_capture_source::{
    ImageCaptureSource, ImageCaptureSourceHandler, OutputCaptureSourceHandler,
    OutputCaptureSourceState, ToplevelCaptureSourceHandler, ToplevelCaptureSourceState,
};
use smithay::wayland::image_copy_capture::{
    BufferConstraints, CaptureFailureReason, CursorSession, CursorSessionRef, DmabufConstraints,
    Frame, FrameRef, ImageCopyCaptureHandler, ImageCopyCaptureState, Session, SessionRef,
};
use smithay::wayland::shm::with_buffer_contents;

use self::area::CaptureArea;
pub(super) use self::captured::CaptureMark;
use self::captured::CapturedToplevels;
use self::copy_sink::{CopySink, SinkCounts};
pub(crate) use self::dest_wait::{DestWait, DestWaitId};
use self::dest_wait::{DestWaitHandle, DestWaits};
pub(crate) use self::indicator::Badge;
use self::indicator::CaptureIndicator;
use self::motion::FrameMotion;
pub(crate) use self::offscreen::{CaptureFrame, OffscreenCapture, OffscreenKey, Offscreens};
use self::redacted::RedactedWaits;
use self::screencopy::Screencopy;
use self::session_log::LoggedSession;
use self::shared::SharedWindows;
pub(crate) use self::tone::CaptureColor;
#[cfg(all(test, feature = "gpu-tests"))]
pub(crate) use self::tone::TONE_HOLD;
use self::tone::{CaptureTones, ToneSource};
use self::withheld::BlackShares;
pub(super) use self::withheld::{HidesTexts, ShownFrame, WindowView};
use super::State;
use super::census_keys::{CAPTURE_FRAMES, CAPTURE_SESSIONS};
use super::client::{ClientCaps, ClientProcess, ClientWarning, first_warning_of};
use super::color::{HdrContent, planned_colors};
use super::output_planes::either;
use crate::capture::{Audience, CaptureScheduler, CursorMode, Due, HideFrom, Pacing, SinkId};
use crate::config::{PolicyCursorCapture, WindowDecorationCapture};
use crate::drm_modifiers::I915_4_TILED;
use crate::elements::scene::{CaptureContent, SceneSnapshot};
use crate::elements::withheld::{RedactedCaptures, Withheld};
use crate::geom_bridge::transform_to_smithay;
use crate::input::OutputId;
use crate::output::capture::{CaptureDest, CaptureEncode, CaptureTone};
use crate::output::planes::Capture as PlaneCapture;
use crate::wm::WindowId;
use crate::wm::export::ExportId;

/// The shm formats a session takes, in the order told: the 8-bit ones the capture encode
/// writes (ADR-010 decision 8; clipped SDR needs no 10 bits).
pub(crate) const SHM_FORMATS: [wl_shm::Format; 4] = [
    wl_shm::Format::Argb8888,
    wl_shm::Format::Xrgb8888,
    wl_shm::Format::Abgr8888,
    wl_shm::Format::Xbgr8888,
];

/// The dmabuf formats a session may take, in the order told: [`SHM_FORMATS`]'s.
const DMABUF_FORMATS: [Fourcc; 4] = [
    Fourcc::Argb8888,
    Fourcc::Xrgb8888,
    Fourcc::Abgr8888,
    Fourcc::Xbgr8888,
];

/// The refresh a captured window's frame callbacks follow when it has no output (60 Hz;
/// ADR-010 decision 6).
const DEFAULT_CAPTURE_INTERVAL: Duration = Duration::from_nanos(16_666_667);

/// How many image-copy sessions (including cursors) and screencopy frames kokeWM holds for one
/// client (G1c-rt-a-1; an A choice, as C7-1 caps a caller's idle holds at 64).
pub(crate) const SESSIONS_PER_CLIENT: usize = 64;
/// How many it holds for all clients.
pub(crate) const SESSIONS: usize = 1024;

/// How many sessions and screencopy frames kokeWM holds, for one client and for all: the main
/// loop walks them all several times an iteration. Past either, a new session is stopped
/// at once (who may capture is ADR-010 decision 15's, unchanged).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct SessionCaps {
    pub(crate) per_client: usize,
    pub(crate) total: usize,
}

impl SessionCaps {
    pub(crate) const DEFAULT: Self = Self {
        per_client: SESSIONS_PER_CLIENT,
        total: SESSIONS,
    };
}

/// A new session would take kokeWM past a cap of [`SessionCaps`].
#[derive(Debug, thiserror::Error)]
enum OverSessionCap {
    #[error("its client holds {held} sessions (limit {limit})")]
    Client { held: usize, limit: usize },
    #[error("all clients hold {held} sessions (limit {limit})")]
    All { held: usize, limit: usize },
}

/// What a capture source is of: kept in its user data from its creation.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum SourceKey {
    Output(OutputId),
    Toplevel(ExportId),
}

impl SourceKey {
    /// Its kind's name in the log and `kokectl debug capture`.
    fn kind(self) -> &'static str {
        match self {
            Self::Output(_) => "output",
            Self::Toplevel(_) => "toplevel",
        }
    }
}

/// What the scheduler paces a sink by: the frames of a source (an output's ride its frames),
/// the cursor's own image on a source, or no source at all: black, which never changes (a
/// screen cast that shows nothing).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Paced {
    Frames(SourceKey),
    Cursor(SourceKey),
    Nothing,
}

/// A session kokeWM holds (dropping it stops it, and logs its end).
struct Held<S> {
    session: S,
    /// Its client, if it was there when the session started.
    client: Option<ClientId>,
    /// Its number (`kokectl debug capture`).
    id: u64,
    key: SourceKey,
    /// A toplevel's scale, fixed when the session started.
    scale: Option<Scale120>,
    sink: CopySink,
    /// The offscreen its frames are drawn on (a toplevel's, the cursor's image), kept while
    /// it lives.
    offscreen: Option<OffscreenKey>,
    /// The changes counted when its offscreen was last asked to draw ([`Capture::changes`]).
    seen: Option<u64>,
    log: LoggedSession,
    /// When it started: a toplevel's session is a share of its window from then (`shared`).
    started: MonoTime,
    /// Counts a session of a toplevel among the captured toplevels (not a cursor session).
    _captured: Option<CaptureMark>,
}

impl<S> Drop for Held<S> {
    fn drop(&mut self) {
        self.log.ended(self.sink.counts());
    }
}

impl<S> Held<S> {
    /// Its frame under way is not delivered but drawn again ([`CopySink::withdraw`]).
    fn withdraw(&mut self, scheduler: &mut CaptureScheduler<Paced>) {
        if self.sink.withdraw() {
            scheduler.ask(self.sink.id);
            self.seen = None;
        }
    }
}

/// The captures of an output's next frame.
#[derive(Debug, Default)]
pub(crate) struct CapturePlan {
    /// The frame carries them: they are shown what its display is.
    pub(crate) riding: Vec<CaptureEncode>,
    /// Another draw of the scene carries them (`redacted`), for each audience that something
    /// in it is hidden from.
    pub(crate) redacted: Vec<RedactedCaptures>,
}

impl CapturePlan {
    /// Adds `captures` for `audience`, which are not shown what is `withheld`.
    fn add(&mut self, audience: Audience, withheld: Withheld, captures: Vec<CaptureEncode>) {
        if withheld.is_empty() {
            self.riding.extend(captures);
        } else if !captures.is_empty() {
            self.redacted.push(RedactedCaptures {
                audience,
                withheld,
                captures,
            });
        }
    }
}

/// The capture globals, the sessions and their sinks.
pub(crate) struct Capture {
    output_sources: OutputCaptureSourceState,
    toplevel_sources: ToplevelCaptureSourceState,
    copy: ImageCopyCaptureState,
    screencopy: Screencopy,
    sessions: Vec<Held<Session>>,
    cursor_sessions: Vec<Held<CursorSession>>,
    /// The toplevels the sessions (not the cursor's) and the casts capture (`captured`).
    captured: CapturedToplevels,
    /// How many of them it holds at most.
    session_caps: SessionCaps,
    census: Census,
    /// When each sink takes its frames.
    scheduler: CaptureScheduler<Paced>,
    /// The dmabufs the renderer draws captures into, once it offered them
    /// ([`capture_dmabuf_formats`]).
    drawable: Vec<(Fourcc, Vec<Modifier>)>,
    /// The dmabufs the sessions may take: those of [`DMABUF_FORMATS`].
    dma: Option<DmabufConstraints>,
    /// The next session's number (`kokectl debug capture`).
    next_id: u64,
    /// How many times something shown changed (a commit, a window that moved, the cursor):
    /// an offscreen asked to draw since the last change has nothing new to draw.
    changes: u64,
    /// The waits of frames for their buffers.
    dest_waits: DestWaits,
    /// The tones of the sources' captures.
    tones: CaptureTones,
    /// The capture indicator's badge (`indicator`).
    indicator: CaptureIndicator,
    /// The windows that wear their decoration's Captured look (`shared`).
    shared: SharedWindows,
    /// The motion of the decorations the shares of windows' frames show (`motion`).
    motion: FrameMotion,
    /// The windows a picture may still show former contents of that a rule hid, and the most a
    /// rule hid them from (`hidden`): one entry for each.
    pictured: Vec<(WindowId, HideFrom)>,
    /// The shares of windows alone, each a window at a scale, that are black (`withheld`).
    black_shares: BlackShares,
    /// The captures that wait since their scene could not be drawn (`redacted`).
    redacted_waits: RedactedWaits,
    /// A test's stand-in for every frame's buffer's fences: frames wait until it is
    /// readable ([`State::hold_capture_frames_on`]).
    #[cfg(test)]
    hold: Option<std::os::fd::OwnedFd>,
    /// How many times a capture's source window was looked up (G1c-rt-a-1's tests count the
    /// walks of the sessions by it).
    #[cfg(test)]
    source_lookups: std::cell::Cell<u64>,
}

impl Capture {
    /// The capture globals on `display`, for the clients that hold the capture cap; the
    /// sessions are counted in `census`.
    pub(crate) fn new(display: &DisplayHandle, census: &Census) -> Self {
        let capture = ClientCaps::filter(ClientCaps::CAPTURE);
        Self {
            output_sources: OutputCaptureSourceState::new_with_filter::<State, _>(
                display,
                capture.clone(),
            ),
            toplevel_sources: ToplevelCaptureSourceState::new_with_filter::<State, _>(
                display,
                capture.clone(),
            ),
            copy: ImageCopyCaptureState::new_with_filter::<State, _>(display, capture),
            screencopy: Screencopy::new(display),
            sessions: Vec::new(),
            cursor_sessions: Vec::new(),
            captured: CapturedToplevels::default(),
            session_caps: SessionCaps::DEFAULT,
            census: census.clone(),
            scheduler: CaptureScheduler::new(),
            drawable: Vec::new(),
            dma: None,
            next_id: 1,
            changes: 0,
            dest_waits: DestWaits::new(census),
            tones: CaptureTones::default(),
            indicator: CaptureIndicator::default(),
            shared: SharedWindows::default(),
            motion: FrameMotion::default(),
            pictured: Vec::new(),
            black_shares: BlackShares::default(),
            redacted_waits: RedactedWaits::default(),
            #[cfg(test)]
            hold: None,
            #[cfg(test)]
            source_lookups: std::cell::Cell::new(0),
        }
    }

    /// A frame of a share that shows its window, if `frame` is one, was given to its client or
    /// consumer: whether the share was black until now, whose cursor is told of and drawn again
    /// (`withheld`).
    pub(in crate::app) fn share_given(&mut self, frame: Option<ShownFrame>) -> bool {
        frame.is_some_and(|frame| self.black_shares.given(frame))
    }

    /// Something shown changed: every offscreen may have something new to draw.
    pub(crate) fn changed(&mut self) {
        self.changes = self.changes.wrapping_add(1);
    }

    /// Whether kokeWM may hold one more session of `client` ([`SessionCaps`]).
    fn room_for(&self, client: Option<&ClientId>) -> Result<(), OverSessionCap> {
        let caps = self.session_caps;
        let all = self.sessions.len() + self.cursor_sessions.len() + self.screencopy.held();
        if all >= caps.total {
            return Err(OverSessionCap::All {
                held: all,
                limit: caps.total,
            });
        }
        let clients = self
            .sessions
            .iter()
            .map(|held| held.client.as_ref())
            .chain(self.cursor_sessions.iter().map(|held| held.client.as_ref()))
            .chain(self.screencopy.clients().map(Some));
        let own = clients.filter(|of| *of == client).count();
        if own >= caps.per_client {
            return Err(OverSessionCap::Client {
                held: own,
                limit: caps.per_client,
            });
        }
        Ok(())
    }

    /// Counts a session in the census for as long as Smithay keeps its data (its
    /// `user_data`): until kokeWM let it go and its client destroyed its objects, so a
    /// session Smithay never frees stays counted.
    fn count(&self, user_data: &UserDataMap) {
        user_data.insert_if_missing_threadsafe(|| self.census.track(CAPTURE_SESSIONS));
    }

    /// The tones of the sources' captures.
    pub(super) fn tones(&self) -> &CaptureTones {
        &self.tones
    }

    /// The tones of the sources' captures, to change.
    pub(super) fn tones_mut(&mut self) -> &mut CaptureTones {
        &mut self.tones
    }

    /// When each sink takes its frames.
    pub(super) fn scheduler(&self) -> &CaptureScheduler<Paced> {
        &self.scheduler
    }

    /// When each sink takes its frames, to change.
    pub(super) fn scheduler_mut(&mut self) -> &mut CaptureScheduler<Paced> {
        &mut self.scheduler
    }

    /// The modifiers of the dmabufs of `code` a capture takes (the renderer's, 4_TILED and
    /// LINEAR first); none before the renderer offered them.
    pub(super) fn dmabuf_modifiers(&self, code: Fourcc) -> &[Modifier] {
        self.drawable
            .iter()
            .find(|(drawn, _)| *drawn == code)
            .map_or(&[], |(_, modifiers)| modifiers)
    }

    /// The render node (`dev_t`) of the captures' dmabufs, once the renderer offered them.
    pub(super) fn dmabuf_node(&self) -> Option<u64> {
        self.dma.as_ref().map(|d| d.node.dev_id())
    }

    /// The constraints of buffers of `size`.
    fn constraints(&self, size: SmithaySize<i32, BufferCoords>) -> BufferConstraints {
        BufferConstraints {
            size,
            shm: SHM_FORMATS.to_vec(),
            dma: self.dma.clone(),
        }
    }
}

/// What a client's frame asks for: its buffer, of the source's size, and what it changed in
/// the buffer.
struct AskedFrame {
    buffer: WlBuffer,
    size: Size<i32, Framebuffer>,
    damage: Vec<Rect<i32, Framebuffer>>,
}

/// One capture session as `kokectl debug capture` shows it.
#[derive(Clone, Debug)]
pub(crate) struct CaptureSessionInfo {
    pub(crate) id: u64,
    /// `output` or `toplevel`.
    pub(crate) source: &'static str,
    /// The output's connector name, or the toplevel's identifier.
    pub(crate) target: String,
    /// `image-copy` or `image-copy-cursor`.
    pub(crate) sink: &'static str,
    pub(crate) process: ClientProcess,
    pub(crate) cursor: CursorMode,
    /// The size of its buffers, if its source is there.
    pub(crate) size: Option<(u32, u32)>,
    /// `shm` or `dmabuf`, once a frame was drawn.
    pub(crate) path: Option<&'static str>,
    /// The time between its frames; `None` while its client asks for each.
    pub(crate) interval: Option<Duration>,
    pub(crate) delivered: u64,
    pub(crate) missed: u64,
    pub(crate) late: u64,
    pub(crate) hdr_clipped: u64,
    pub(crate) hdr_tonemapped: u64,
    /// The frames its client asked for that no output's frame carries yet (0 or 1; the
    /// tests', `kokectl debug capture` does not show it).
    #[cfg(test)]
    pub(crate) waiting: usize,
}

/// The source's key, if it got one when it was made.
fn key_of(source: &ImageCaptureSource) -> Option<SourceKey> {
    source.user_data().get::<SourceKey>().copied()
}

/// The dmabuf formats and modifiers a capture takes, of those `render` holds: the four of
/// [`DMABUF_FORMATS`] and an HDR cast's XR30, each with 4_TILED and LINEAR before the others
/// (render compression last; ADR-010 decision 13). A format the renderer does not draw is
/// left out.
fn capture_dmabuf_formats(render: &FormatSet) -> Vec<(Fourcc, Vec<Modifier>)> {
    let rank = |m: &Modifier| match *m {
        m if m == I915_4_TILED => 0,
        Modifier::Linear => 1,
        _ => 2,
    };
    DMABUF_FORMATS
        .into_iter()
        .chain([Fourcc::Xrgb2101010])
        .filter_map(|code| {
            let mut modifiers: Vec<Modifier> = render
                .iter()
                .filter(|f| f.code == code)
                .map(|f| f.modifier)
                .filter(|m| *m != Modifier::Invalid)
                .collect();
            modifiers.sort_by_key(|m| (rank(m), u64::from(*m)));
            modifiers.dedup();
            (!modifiers.is_empty()).then_some((code, modifiers))
        })
        .collect()
}

/// `size` in the buffer coordinates Smithay takes.
fn smithay_size(size: Size<i32, Framebuffer>) -> SmithaySize<i32, BufferCoords> {
    (size.w(), size.h()).into()
}

impl State {
    /// Offers dmabufs to the captures: buffers of the formats and modifiers of `render` (the
    /// renderer's render formats) on the render node `node` (`dev_t`). Without it they take
    /// shm buffers and memfds only.
    pub(crate) fn offer_capture_dmabuf(&mut self, node: u64, render: &FormatSet) {
        self.capture.drawable = capture_dmabuf_formats(render);
        let mut formats = self.capture.drawable.clone();
        formats.retain(|(code, _)| DMABUF_FORMATS.contains(code));
        self.capture.dma = match DrmNode::from_dev_id(node) {
            Ok(node) if !formats.is_empty() => Some(DmabufConstraints { node, formats }),
            Ok(_) => None,
            Err(e) => {
                tracing::warn!(%e, "the capture sessions take no dmabuf");
                None
            }
        };
    }

    /// The scale of `key`'s source now: an output's, or a toplevel's output's.
    pub(super) fn source_scale(&self, key: SourceKey) -> Option<Scale120> {
        let output = match key {
            SourceKey::Output(id) => id,
            SourceKey::Toplevel(id) => self.output_of_window(self.toplevel_list.window(id)?)?,
        };
        Some(self.outputs.get(output)?.frame.scale())
    }

    /// The size of the buffers of `key`'s source (a toplevel at `scale`, its own output's
    /// if none), or `None` once the source is gone.
    pub(super) fn source_size(
        &self,
        key: SourceKey,
        scale: Option<Scale120>,
    ) -> Option<Size<i32, Framebuffer>> {
        match key {
            SourceKey::Output(id) => Some(self.outputs.get(id)?.frame.mode_size()),
            SourceKey::Toplevel(id) => {
                let window = self.toplevel_list.window(id)?;
                let scale = scale.or_else(|| self.source_scale(key))?;
                Some(self.capture_area(window)?.pixels(scale)?.size())
            }
        }
    }

    /// What a capture of `window` shows (`area`): its geometry, and under `[capture]
    /// window_decoration = "frame"` the band of its frame as it shows now (none for a window
    /// kokeWM does not decorate now: client-side, fullscreen; judgment-log 144.3); `None` once
    /// it is gone.
    fn capture_area(&self, window: WindowId) -> Option<CaptureArea> {
        let record = self.windows.get(window)?;
        let around = match self.config().capture.window_decoration {
            WindowDecorationCapture::Frame => self.shown_insets(record.window()),
            WindowDecorationCapture::None => crate::decor::Insets::NONE,
        };
        Some(CaptureArea::new(record.window().geometry().size, around))
    }

    /// What a frame of `window`'s capture at `scale` asks of its offscreen besides the
    /// window's layer: the frame to show and where its pixels lie, if the capture takes a band
    /// of the frame (judgment-log 144.3); `None` for the geometry alone.
    pub(super) fn capture_frame(&self, window: WindowId, scale: Scale120) -> Option<CaptureFrame> {
        let area = self.capture_area(window).filter(CaptureArea::has_band)?;
        Some(CaptureFrame {
            window,
            pixels: area.pixels(scale)?,
        })
    }

    /// The size a share of `window` shows, in the desktop's logical pixels (what
    /// `RecordWindow`'s parameters tell); `None` once it is gone.
    pub(super) fn share_size(&self, window: WindowId) -> Option<(u32, u32)> {
        Some(self.capture_area(window)?.logical_size())
    }

    /// Where what a share of `window` shows is on the desktop; `None` while it is not shown.
    pub(super) fn share_rect(&self, window: WindowId) -> Option<Rect<f64, GlobalLogical>> {
        let frame = self.windows.shown_at(window)?;
        let origin = match self.config().capture.window_decoration {
            WindowDecorationCapture::Frame => frame,
            WindowDecorationCapture::None => {
                self.geometry_corner(self.windows.get(window)?.window(), frame)
            }
        };
        let (width, height) = self.share_size(window)?;
        let size = Size::new(f64::from(width), f64::from(height)).ok()?;
        Rect::new(origin, size).ok()
    }

    /// The scale a session of `key` draws at: its own (`scale`, a toplevel's, fixed when it
    /// started), else its source's now.
    pub(super) fn session_scale(
        &self,
        key: SourceKey,
        scale: Option<Scale120>,
    ) -> Option<Scale120> {
        scale.or_else(|| self.source_scale(key))
    }

    /// The size of the cursor's buffers on `key`'s source (at `scale`, its own if none):
    /// the cursor's image now; the theme's size if the cursor is hidden. `None` once the
    /// source is gone.
    fn cursor_size(
        &mut self,
        key: SourceKey,
        scale: Option<Scale120>,
    ) -> Option<Size<i32, Framebuffer>> {
        // The source must still be there.
        self.source_size(key, scale)?;
        let scale = self.session_scale(key, scale)?;
        match self.cursor_capture(scale) {
            Some(cursor) => Size::new(cursor.size.w(), cursor.size.h()).ok(),
            None => {
                let px = crate::cursor::pixel_size(self.cursor_settings().size, scale);
                let px = i32::try_from(px).ok()?;
                Size::new(px, px).ok()
            }
        }
    }

    /// Where the cursor's hotspot is in the buffers of `key`'s source (a toplevel's at
    /// `scale`), after the source's transform; `None` while the pointer is not on the source
    /// (on no output, off the output, off the shown window), and on a window whose captures are
    /// not shown it.
    pub(super) fn cursor_position(
        &self,
        key: SourceKey,
        scale: Option<Scale120>,
    ) -> Option<SmithayPoint<i32, BufferCoords>> {
        if self.cursor_withheld(key) {
            return None;
        }
        self.cursor_on(key, scale)
    }

    /// [`Self::cursor_position`] in a frame that shows the source, whatever the ones before did.
    pub(super) fn cursor_on(
        &self,
        key: SourceKey,
        scale: Option<Scale120>,
    ) -> Option<SmithayPoint<i32, BufferCoords>> {
        if !self.input.pointer_inside() {
            return None;
        }
        let at = self.pointer_location();
        match key {
            SourceKey::Output(id) => {
                let frame = self.outputs.get(id)?.frame;
                if !self.shows_pointer(id) || !frame.logical_rect().to_f64().contains_point(at) {
                    return None;
                }
                // After the output's transform (the protocol's "transformed buffer pixel
                // coordinates"; ADR-010 decision 7): where the tip shows on the output.
                let tip = frame.snap(at).ok()?;
                Some((tip.x(), tip.y()).into())
            }
            SourceKey::Toplevel(id) => {
                let window = self.toplevel_list.window(id)?;
                if self.windows.desk(window) != self.pointer_desk() {
                    return None;
                }
                let frame = self.windows.shown_at(window)?;
                let corner = self.geometry_corner(self.windows.get(window)?.window(), frame);
                let scale = self.session_scale(key, scale)?;
                let (x, y) = self.capture_area(window)?.pixel_of(
                    at.x() - corner.x(),
                    at.y() - corner.y(),
                    scale,
                )?;
                Some((x, y).into())
            }
        }
    }

    /// The transform the frames of `key`'s source are told: an output's, normal for a
    /// toplevel.
    fn source_transform(&self, key: SourceKey) -> smithay::utils::Transform {
        match key {
            SourceKey::Output(id) => self
                .outputs
                .get(id)
                .map_or(smithay::utils::Transform::Normal, |o| {
                    transform_to_smithay(o.frame.transform())
                }),
            SourceKey::Toplevel(_) => smithay::utils::Transform::Normal,
        }
    }

    /// The window of `key`'s source, if it is a toplevel's that is still there.
    pub(super) fn source_window(&self, key: SourceKey) -> Option<WindowId> {
        #[cfg(test)]
        self.capture.source_lookups.update(|n| n.saturating_add(1));
        match key {
            SourceKey::Toplevel(id) => self.toplevel_list.window(id),
            SourceKey::Output(_) => None,
        }
    }

    /// The interval a captured window's frame callbacks follow while no output shows it
    /// (ADR-010 decision 6): its output's refresh (60 Hz without one), while one of its
    /// sessions or casts lives (`captured`: no walk of them); `None` while it is not
    /// captured.
    pub(super) fn capture_interval(&self, window: WindowId) -> Option<Duration> {
        let captured =
            (self.toplevel_list.id_of(window)).is_some_and(|id| self.capture.captured.captures(id));
        if !captured {
            return None;
        }
        let refresh = self
            .output_of_window(window)
            .and_then(|output| self.outputs.get(output))
            .and_then(|entry| entry.output.current_mode())
            .and_then(|mode| u64::try_from(mode.refresh).ok())
            .filter(|&mhz| mhz > 0);
        Some(refresh.map_or(DEFAULT_CAPTURE_INTERVAL, |mhz| {
            Duration::from_nanos(1_000_000_000_000 / mhz)
        }))
    }

    /// Makes every session follow its source (once per loop iteration): one whose source
    /// is gone stops, one whose buffer size changed is told its new constraints, a cursor
    /// session is told where the cursor is. Then the sinks take the renderer's answers and
    /// deliver their completed frames; a frame that no frame drew asks again.
    pub(super) fn follow_capture_sources(&mut self) {
        self.follow_black_shares();
        let sessions = std::mem::take(&mut self.capture.sessions);
        let mut repace = Vec::new();
        self.capture.sessions = sessions
            .into_iter()
            .filter_map(|held| {
                let size = self.source_size(held.key, held.scale).map(smithay_size);
                if self.follow(&held.session, held.key, size) {
                    return Some(held);
                }
                self.capture.scheduler.remove(held.sink.id);
                repace.extend(self.source_window(held.key));
                None
            })
            .collect();
        let mut sessions = std::mem::take(&mut self.capture.cursor_sessions);
        sessions.retain(|held| {
            let size = self.cursor_size(held.key, held.scale).map(smithay_size);
            let kept = self.follow_cursor(&held.session, held.key, size);
            if kept {
                self.tell_cursor(&held.session, held.key, held.scale);
            } else {
                self.capture.scheduler.remove(held.sink.id);
            }
            kept
        });
        self.capture.cursor_sessions = sessions;
        self.capture.copy.cleanup();
        for window in repace {
            self.pace_window(window);
        }
        self.retain_capture_clocks();
        let (outputs, windows) = (&self.outputs, &self.windows);
        self.capture.tones.retain(|source| match source {
            ToneSource::Output(id) => outputs.get(id).is_some(),
            ToneSource::Window(id) => windows.get(id).is_some(),
        });
        self.follow_cast_sources(self.clock.now());
        self.follow_sinks();
        self.follow_screenshots();
        self.follow_agent_observations();
        self.agent_settle_waits();
    }

    /// The shares of windows that live now, each with when it started: the image-copy
    /// sessions of toplevels (not the cursor's) and the window casts since their nodes came.
    fn window_shares(&self) -> Vec<(WindowId, MonoTime)> {
        self.capture
            .sessions
            .iter()
            .filter_map(|held| Some((self.source_window(held.key)?, held.started)))
            .chain(self.cast_shares())
            .collect()
    }

    /// Follows which windows wear their decoration's Captured look (`shared`; once a loop,
    /// after the sessions and the casts followed their sources): the windows still there whose
    /// look turns on (true) or off (false) now, each turn an INFO line by the window's id and
    /// the count alone.
    pub(super) fn follow_shared_windows(&mut self) -> Vec<(WindowId, bool)> {
        if self.capture.captured.is_empty() && self.capture.shared.is_empty() {
            return Vec::new();
        }
        let shares = self.window_shares();
        let now = self.clock.now();
        let mut turned = self.capture.shared.follow(now, shares);
        turned.retain(|(window, _)| self.windows.get(*window).is_some());
        let wearing = self.capture.shared.wearing();
        for &(window, on) in &turned {
            if on {
                tracing::info!(window = %window, wearing, "a shared window wears its look");
            } else {
                tracing::info!(
                    window = %window,
                    wearing,
                    "a window no longer shared puts its look off"
                );
            }
        }
        turned
    }

    /// When a window's Captured look turns next without a share starting or ending.
    pub(super) fn shared_looks_deadline(&self) -> Option<MonoTime> {
        self.capture.shared.deadline()
    }

    /// The shares of windows' frames live now (`"frame"`: an image-copy session of a window that
    /// is not a cursor's, a window cast of it, the window having a band), each a window at the
    /// share's scale, once each, in order: each toplevel captured is looked at once at each
    /// scale its captures were fixed at (`captured`), not once a capture.
    pub(crate) fn frame_shares(&self) -> Vec<(WindowId, Scale120)> {
        let mut shares = self.streamed_windows();
        shares.retain(|&(id, _)| self.capture_area(id).is_some_and(|a| a.has_band()));
        shares.into_iter().collect()
    }

    /// The streams of windows live now, each a window at the stream's scale:
    /// [`Self::frame_shares`] without its band filter.
    fn streamed_windows(&self) -> BTreeSet<(WindowId, Scale120)> {
        let shares = self.capture.captured.shares().into_iter();
        shares
            .filter_map(|(id, scale)| {
                let key = SourceKey::Toplevel(id);
                Some((self.source_window(key)?, self.session_scale(key, scale)?))
            })
            .collect()
    }

    /// The streams of windows live now (an image-copy session of a window that is not a
    /// cursor's, a window cast of it), each a window at the stream's scale with the size of
    /// its buffers, once each, in order: [`Self::frame_shares`] without its band filter (the
    /// geometry's streams too: `window_decoration = "none"`, client-side and fullscreen
    /// windows). What a window shot leaves room for in the offscreen pool (judgment-log
    /// 149.7, plan D10 [R7]).
    pub(crate) fn window_streams(&self) -> Vec<(WindowId, Scale120, Size<i32, Framebuffer>)> {
        let mut streams = BTreeMap::new();
        for (id, scale) in self.capture.captured.shares() {
            let key = SourceKey::Toplevel(id);
            let Some(window) = self.source_window(key) else {
                continue;
            };
            let Some(scale) = self.session_scale(key, scale) else {
                continue;
            };
            if let Some(size) = self.source_size(key, Some(scale)) {
                streams.entry((window, scale)).or_insert(size);
            }
        }
        (streams.into_iter())
            .map(|((window, scale), size)| (window, scale, size))
            .collect()
    }

    /// Whether the captures of `window` hold a tone (tests).
    #[cfg(test)]
    pub(crate) fn window_tone_held(&self, window: WindowId) -> bool {
        self.capture.tones.holds(ToneSource::Window(window))
    }

    /// The windows of [`Self::frame_shares`], once each, in order.
    pub(super) fn frame_shared_windows(&self) -> Vec<WindowId> {
        let mut windows: Vec<WindowId> = (self.frame_shares().into_iter())
            .map(|(window, _)| window)
            .collect();
        windows.dedup();
        windows
    }

    /// Counts a cast of `key` (a toplevel's at `scale`) among the captured toplevels while the
    /// mark lives (`captured`); none for an output's.
    pub(super) fn mark_captured(
        &self,
        key: SourceKey,
        scale: Option<Scale120>,
    ) -> Option<CaptureMark> {
        self.capture.captured.mark(key, scale)
    }

    /// Follows the motion of the decorations that the shares of windows' frames show
    /// (`motion`; once a loop, in the flush: judgment-log 144.7): `moving`, those of
    /// [`Self::frame_shared_windows`] whose decorations move at `now`. The shares of a window
    /// sampled now draw their next frame whatever changed (an image-copy session's next frame
    /// it asks for, a cast's next frame due); the other captures are not told.
    pub(super) fn follow_frame_motion(&mut self, now: MonoTime, moving: &[WindowId]) {
        if moving.is_empty() && self.capture.motion.is_empty() {
            return;
        }
        let moving: Vec<(WindowId, Duration)> = (moving.iter())
            .map(|&window| {
                let every = self.capture_interval(window);
                (window, every.unwrap_or(DEFAULT_CAPTURE_INTERVAL))
            })
            .collect();
        for window in self.capture.motion.follow(now, &moving) {
            let sessions = std::mem::take(&mut self.capture.sessions);
            self.capture.sessions = (sessions.into_iter())
                .map(|mut held| {
                    if self.source_window(held.key) == Some(window) {
                        held.seen = None;
                    }
                    held
                })
                .collect();
            self.cast_window_changed(window);
        }
    }

    /// When the motion of a shared window's decoration is next sampled (`motion`).
    pub(super) fn frame_motion_deadline(&self) -> Option<MonoTime> {
        self.capture.motion.deadline()
    }

    /// Window `id`'s mapping ended (it unmapped, or went): a share of a later mapping counts
    /// its second afresh (judgment-log 144.5).
    pub(super) fn forget_shared_window(&mut self, id: WindowId) {
        self.capture.shared.forget(id);
    }

    /// Whether any cursor capture sessions currently exist.
    pub(super) fn has_cursor_sessions(&self) -> bool {
        !self.capture.cursor_sessions.is_empty()
    }

    /// The scales the cursor's own image is drawn at for the cursor sessions now (the
    /// cursor's cache keeps their sizes as it keeps the outputs').
    pub(super) fn cursor_session_scales(&self) -> Vec<Scale120> {
        self.capture
            .cursor_sessions
            .iter()
            .filter_map(|held| self.session_scale(held.key, held.scale))
            .collect()
    }

    /// Tells the cursor session `session` of `key`'s source where the cursor's hotspot is;
    /// that the cursor left while it shows no image (hidden, a surface without a pixel): an
    /// image that is not there meets nothing of the source. The hotspot goes first: Smithay
    /// tells the hotspot it knows when the cursor enters.
    fn tell_cursor(&mut self, session: &CursorSessionRef, key: SourceKey, scale: Option<Scale120>) {
        let Some(cursor) = self
            .session_scale(key, scale)
            .and_then(|scale| self.cursor_capture(scale))
        else {
            session.set_cursor_pos(None);
            return;
        };
        session.set_cursor_hotspot((cursor.hotspot.x(), cursor.hotspot.y()));
        session.set_cursor_pos(self.cursor_position(key, scale));
    }

    /// The sinks take the renderer's answers and deliver their completed frames.
    fn follow_sinks(&mut self) {
        let now = self.clock.now();
        let mut again = false;
        let mut sessions = std::mem::take(&mut self.capture.sessions);
        for held in &mut sessions {
            let transform = self.source_transform(held.key);
            held.sink.set_transform(transform);
            let size = self.source_size(held.key, held.scale);
            let followed = follow_sink(
                &mut self.capture.scheduler,
                &mut held.sink,
                (&mut held.seen, size),
                now,
            );
            again |= followed.again;
            again |= self.capture.share_given(followed.shown);
        }
        self.capture.sessions = sessions;
        for held in &mut self.capture.cursor_sessions {
            let followed = follow_sink(
                &mut self.capture.scheduler,
                &mut held.sink,
                (&mut held.seen, None),
                now,
            );
            again |= followed.again;
        }
        again |= self.follow_casts(now);
        again |= self.capture.screencopy.follow(&self.outputs, now);
        if again {
            self.redraw_capture();
        }
    }

    /// How the captures that ride on output `id`'s frames stop its planes (ADR-028 decision
    /// 9, m5a-plan 3 の 10): its image-copy sessions, screencopies and screen casts, by how
    /// they show the cursor (one that embeds it reads the cursor tile; a metadata cast whose last frame had
    /// the policy's cursor drawn in embeds it until a frame does not: judgment-log 140). A
    /// window's capture is drawn from the window's layer and does not ride; a screenshot rides
    /// only the frame that takes it (the frame's captures, `output_planes::riding`).
    pub(crate) fn capture_on_output(&self, id: OutputId) -> PlaneCapture {
        let key = SourceKey::Output(id);
        self.capture
            .sessions
            .iter()
            .filter(|held| held.key == key)
            .map(|held| held.sink.cursor())
            .chain(self.screencast.cursor_modes(key))
            .chain(self.capture.screencopy.cursor_modes(id))
            .map(|mode| match mode {
                CursorMode::Embedded => PlaneCapture::Embedded,
                CursorMode::Hidden | CursorMode::Metadata => PlaneCapture::NoCursor,
            })
            .fold(PlaneCapture::None, either)
    }

    /// The captures of output `id` that its next frame carries (ADR-010 decision 2): the
    /// frames of its sessions that are due and wait to ride, screencopies and screenshots' parts
    /// (`app::screenshot`), each encoded as the output's `scene` asks ([`CaptureColor`]); those
    /// that something in it is hidden from apart ([`CapturePlan`]). A
    /// frame that carries none still follows the tone the output's captures hold (J-2951's
    /// R-1). Under `[capture] policy_cursor = "embed"`, a frame whose scene shows a cursor of
    /// the policy's has its metadata casts draw it in (judgment-log 140).
    pub(crate) fn capture_plan(&mut self, id: OutputId, scene: &SceneSnapshot) -> CapturePlan {
        let now = self.clock.now();
        self.forget_former_contents();
        let key = Paced::Frames(SourceKey::Output(id));
        // The output draws a frame: its paced sinks take what it shows at their deadlines
        // (a frame that shows nothing new is answered `Unchanged`).
        self.capture.scheduler.source_changed(key);
        let due = self.capture.scheduler.due(key, now);
        if due.is_empty() && !self.screenshots_wait_on(id) && !self.capture.screencopy.waits_on(id)
        {
            if self.capture.tones.holds(ToneSource::Output(id)) {
                self.output_capture_color(id, scene, now);
            }
            return CapturePlan::default();
        }
        let color = self.output_capture_color(id, scene, now);
        let mut plan = CapturePlan::default();
        if let Some(withheld) = self.withheld_now(id, Audience::Share, scene) {
            let shares = self.shares_plan(id, scene, due, color);
            plan.add(Audience::Share, withheld, shares);
        }
        if self.screenshots_wait_on(id)
            && let Some(withheld) = self.withheld_now(id, Audience::Shot, scene)
        {
            let shots = self.screenshot_plan(id, color.tone);
            plan.add(Audience::Shot, withheld, shots);
        }
        plan
    }

    /// What of output `id`'s `scene` its captures for `audience` are not shown; `None` while
    /// they wait since a draw without it failed (`redacted`).
    fn withheld_now(
        &self,
        id: OutputId,
        audience: Audience,
        scene: &SceneSnapshot,
    ) -> Option<Withheld> {
        let withheld = self.withheld_from(audience, scene);
        let waits = !withheld.is_empty() && self.capture.redacted_waits.wait((id, audience));
        (!waits).then_some(withheld)
    }

    /// The frames of output `id`'s `due` sinks and its screencopies that its `scene` is encoded
    /// into with `color`.
    fn shares_plan(
        &mut self,
        id: OutputId,
        scene: &SceneSnapshot,
        due: Vec<(SinkId, Due)>,
        color: CaptureColor,
    ) -> Vec<CaptureEncode> {
        let now = self.clock.now();
        // The policy's cursor drawn for this very frame: a metadata cast draws it in.
        let embeds = self.config().capture.policy_cursor == PolicyCursorCapture::Embed
            && scene.cursor_decoration.is_some();
        // What the frames drawn now are told (E1-04: not what the output has once they
        // completed).
        let transform = self.source_transform(SourceKey::Output(id));
        let mut shares = Vec::new();
        for (sink_id, due) in due {
            let Some(held) = self
                .capture
                .sessions
                .iter_mut()
                .find(|h| h.sink.id == sink_id)
            else {
                let cursor = self.cursor_position(SourceKey::Output(id), None);
                shares.extend(self.ride_cast(sink_id, (due, now), color, (cursor, embeds), None));
                continue;
            };
            held.sink.set_transform(transform);
            shares.extend(held.sink.ride(now, due == Due::Always, color, None));
        }
        shares.extend(
            self.capture
                .screencopy
                .plan(id, &self.outputs, color.tone, now),
        );
        shares
    }

    /// The sources' captures stay tone mapped for `hold` after they stopped showing HDR
    /// content, from now on (a test's shorter hold than [`tone::TONE_HOLD`]).
    #[cfg(test)]
    pub(crate) fn set_capture_tone_hold(&mut self, hold: Duration) {
        self.capture.tones = CaptureTones::with_hold(hold);
    }

    /// What output `id`'s captures are encoded with at `now`, its scene being `scene`: tone
    /// mapped while an HDR window (one that opaque windows in front of it cover is not shown)
    /// or an HDR layer-shell surface (J-2935: a video wallpaper's is client content as a
    /// window's is) shows there ([`HdrContent::shown_in`]), and for a second after.
    fn output_capture_color(
        &mut self,
        id: OutputId,
        scene: &SceneSnapshot,
        now: koke_time::MonoTime,
    ) -> CaptureColor {
        let content = self
            .output_frame(id)
            .map(|frame| HdrContent::shown_in(scene, frame.logical_rect()))
            .unwrap_or_default();
        CaptureColor {
            tone: self
                .capture
                .tones
                .follow(ToneSource::Output(id), content.hdr, now),
            beyond_white: content.beyond_white,
        }
    }

    /// What `window`'s captures, drawn from its layer, are encoded with at `now`: as an
    /// output's, by what the window itself shows (m5b-plan 4.11). The layer holds the
    /// window's decoded values: a window that an SDR output shows through the clamp (managed
    /// color within SDR white, its colors maybe outside BT.709) is gamut mapped as the output
    /// maps it, where the clip would cut those colors channel by channel (J-3043).
    pub(super) fn window_capture_color(
        &mut self,
        window: WindowId,
        now: koke_time::MonoTime,
    ) -> CaptureColor {
        let (content, clamped) = self
            .windows
            .get(window)
            .map(|record| {
                let adapt = planned_colors().window(record.window()).adapt();
                let clamped = adapt.is_some_and(|a| a.kind() == AdaptKind::ClampOnly);
                (HdrContent::of(record.window()), clamped)
            })
            .unwrap_or_default();
        let tone = match self
            .capture
            .tones
            .follow(ToneSource::Window(window), content.hdr, now)
        {
            CaptureTone::Clip if clamped => CaptureTone::GamutMapped,
            tone => tone,
        };
        CaptureColor {
            tone,
            beyond_white: content.beyond_white,
        }
    }

    /// The frames of the captures drawn on offscreens of their own that are due now
    /// (ADR-010 decision 5): a toplevel's window at its session's scale, the cursor's own
    /// image; a cast's window, and the cursor's image of a cast that tells it
    /// (`app::screencast`). A session's first frame is forced; a later one is asked for
    /// only if something changed since its offscreen was last asked to draw (the drawer then
    /// finds what changed in it, or answers that nothing did). `hides` is asked of a window's
    /// that is dressed in its decoration.
    pub(crate) fn offscreen_captures(
        &mut self,
        hides: &mut HidesTexts<'_>,
    ) -> Vec<OffscreenCapture> {
        let now = self.clock.now();
        let changes = self.capture.changes;
        let due = self.capture.scheduler.due_by_id(now);
        let mut jobs = Vec::new();
        let mut sessions = std::mem::take(&mut self.capture.sessions);
        for held in &mut sessions {
            let Some(window) = self.source_window(held.key) else {
                continue;
            };
            let (Some(size), Some(scale)) = (
                self.source_size(held.key, held.scale),
                self.session_scale(held.key, held.scale),
            ) else {
                continue;
            };
            let to_draw = is_to_draw(&due, held, changes).is_some();
            let view = if to_draw {
                self.dressed_view(window, scale, now, hides)
            } else {
                self.window_view(window, scale, now)
            };
            let Some(view) = view else {
                continue;
            };
            let shown = to_draw.then(|| self.share_asked(window, scale, view.is_black()));
            jobs.extend(offscreen_job(
                &due,
                held,
                (size, scale, view.content, view.frame),
                (changes, view.color, shown.flatten()),
                now,
            ));
        }
        self.capture.sessions = sessions;
        let mut sessions = std::mem::take(&mut self.capture.cursor_sessions);
        for held in &mut sessions {
            if self.cursor_withheld(held.key) {
                continue;
            }
            let Some(scale) = self.session_scale(held.key, held.scale) else {
                continue;
            };
            let Some(cursor) = self.cursor_capture(scale) else {
                continue;
            };
            let Ok(size) = Size::new(cursor.size.w(), cursor.size.h()) else {
                continue;
            };
            // The cursor's image is SDR content.
            jobs.extend(offscreen_job(
                &due,
                held,
                (size, scale, cursor.content, None),
                (changes, CaptureColor::default(), None),
                now,
            ));
        }
        self.capture.cursor_sessions = sessions;
        jobs.extend(self.cast_offscreen_captures(now, changes, hides));
        jobs
    }

    /// The device was lost (ADR-010 decision 14): submitted screencopies and session frames
    /// drawn on it fail. Waiting session frames ride the new device (its scenes are new).
    /// Called before the lost device is dropped, so that no capture keeps what it drew
    /// with.
    pub(crate) fn capture_device_lost(&mut self) {
        let mut failed = 0;
        for held in &mut self.capture.sessions {
            failed += usize::from(held.sink.device_lost());
            held.seen = None;
        }
        for held in &mut self.capture.cursor_sessions {
            failed += usize::from(held.sink.device_lost());
            held.seen = None;
        }
        failed += self.casts_device_lost();
        failed += self.capture.screencopy.device_lost();
        if failed > 0 {
            tracing::info!(
                failed,
                "the device's loss failed the capture frames it drew"
            );
        }
        self.screenshots_device_lost();
    }

    /// How many sinks the capture scheduler looked at for the due ones since the last call.
    #[cfg(test)]
    pub(crate) fn take_capture_sink_visits(&self) -> u64 {
        self.capture.scheduler.take_visits()
    }

    /// How many times a capture's source window was looked up since the last call.
    #[cfg(test)]
    pub(crate) fn take_capture_source_lookups(&self) -> u64 {
        self.capture.source_lookups.take()
    }

    /// Caps of a test's in place of [`SessionCaps::DEFAULT`].
    #[cfg(test)]
    pub(crate) fn set_capture_session_caps(&mut self, caps: SessionCaps) {
        self.capture.session_caps = caps;
    }

    /// The capture sessions now, in the order they started (`kokectl debug capture`).
    pub(crate) fn capture_sessions(&mut self) -> Vec<CaptureSessionInfo> {
        let mut infos = Vec::new();
        let sessions = std::mem::take(&mut self.capture.sessions);
        for held in &sessions {
            let size = self.source_size(held.key, held.scale);
            infos.push(self.session_info(held, size));
        }
        self.capture.sessions = sessions;
        let sessions = std::mem::take(&mut self.capture.cursor_sessions);
        for held in &sessions {
            let size = self.cursor_size(held.key, held.scale);
            infos.push(self.session_info(held, size));
        }
        self.capture.cursor_sessions = sessions;
        infos.sort_by_key(|info| info.id);
        infos
    }

    fn session_info<S>(
        &self,
        held: &Held<S>,
        size: Option<Size<i32, Framebuffer>>,
    ) -> CaptureSessionInfo {
        let target = match held.key {
            SourceKey::Output(id) => self
                .outputs
                .get(id)
                .map(|entry| entry.identity.connector.clone())
                .unwrap_or_default(),
            SourceKey::Toplevel(id) => self.toplevel_list.identifier(id),
        };
        let SinkCounts {
            delivered,
            hdr_clipped,
            hdr_tonemapped,
            path,
        } = held.sink.counts();
        let (missed, late) = self
            .capture
            .scheduler
            .counts(held.sink.id)
            .unwrap_or_default();
        CaptureSessionInfo {
            id: held.id,
            source: held.log.source(),
            target,
            sink: held.log.sink(),
            process: held.log.process().clone(),
            cursor: held.sink.cursor(),
            size: size.map(|s| (s.w().unsigned_abs(), s.h().unsigned_abs())),
            path: path.map(|p| p.name()),
            interval: None,
            delivered,
            missed,
            late,
            hdr_clipped,
            hdr_tonemapped,
            #[cfg(test)]
            waiting: held.sink.waiting_frames(),
        }
    }

    /// Asks the outputs for a frame, for a capture that waits for one (and the offscreens,
    /// as it counts as a change).
    fn redraw_capture(&mut self) {
        self.redraw_moved();
    }

    /// Tells `session` its new size; false once its source is gone (`size` is `None`).
    fn follow(
        &self,
        session: &SessionRef,
        key: SourceKey,
        size: Option<SmithaySize<i32, BufferCoords>>,
    ) -> bool {
        let Some(size) = size else {
            tracing::debug!(?key, "a capture session's source went; it stops");
            return false;
        };
        if session.current_constraints().map(|c| c.size) != Some(size) {
            session.update_constraints(self.capture.constraints(size));
        }
        true
    }

    /// As [`Self::follow`], for a cursor session.
    fn follow_cursor(
        &self,
        session: &CursorSessionRef,
        key: SourceKey,
        size: Option<SmithaySize<i32, BufferCoords>>,
    ) -> bool {
        let Some(size) = size else {
            tracing::debug!(?key, "a cursor session's source went; it stops");
            return false;
        };
        if session.current_constraints().map(|c| c.size) != Some(size) {
            session.update_constraints(self.capture.constraints(size));
        }
        true
    }

    /// Where `frame` is drawn, and the size and damage it asks for: its buffer, if it is
    /// one the session takes (`size`, one of the formats told); `BufferConstraints`
    /// otherwise, `Stopped` once the source is gone (`size` is `None`).
    fn asked_frame(
        &self,
        size: Option<Size<i32, Framebuffer>>,
        frame: &Frame,
    ) -> Result<AskedFrame, CaptureFailureReason> {
        let refused = CaptureFailureReason::BufferConstraints;
        let size = size.ok_or(CaptureFailureReason::Stopped)?;
        let buffer = frame.buffer();
        let fits = match buffer_type(&buffer) {
            Some(BufferType::Shm) => with_buffer_contents(&buffer, |_, _, data| {
                (data.width, data.height) == (size.w(), size.h())
                    && SHM_FORMATS.contains(&data.format)
            })
            .unwrap_or(false),
            Some(BufferType::Dma) => get_dmabuf(&buffer).is_ok_and(|d: &Dmabuf| {
                let format = d.format();
                (d.size().w, d.size().h) == (size.w(), size.h())
                    && self.capture.dma.as_ref().is_some_and(|dma| {
                        dma.formats.iter().any(|(code, mods)| {
                            *code == format.code && mods.contains(&format.modifier)
                        })
                    })
            }),
            _ => false,
        };
        if !fits {
            return Err(refused);
        }
        let full = Rect::from_size(size);
        let damage = frame
            .damage()
            .iter()
            .filter_map(|r| {
                Rect::from_edges(
                    r.loc.x,
                    r.loc.y,
                    r.loc.x.saturating_add(r.size.w),
                    r.loc.y.saturating_add(r.size.h),
                )
                .ok()
            })
            .filter_map(|r| r.intersection(&full))
            .collect();
        Ok(AskedFrame {
            buffer,
            size,
            damage,
        })
    }

    /// Starts holding a session of `key` made by `client`, whose frames are drawn by `sink`
    /// (on an offscreen of its own unless it is an output's).
    fn hold<S>(
        &mut self,
        session: S,
        client: Option<&smithay::reexports::wayland_server::Client>,
        key: SourceKey,
        cursor: CursorMode,
        sink: &'static str,
    ) -> Held<S> {
        let scale = match key {
            SourceKey::Output(_) => None,
            SourceKey::Toplevel(_) => self.source_scale(key),
        };
        // An output's frames ride its frames; the others are drawn on offscreens.
        let (paced, rides) = match cursor {
            CursorMode::Metadata => (Paced::Cursor(key), false),
            CursorMode::Hidden | CursorMode::Embedded => {
                (Paced::Frames(key), matches!(key, SourceKey::Output(_)))
            }
        };
        let now = self.clock.now();
        let id = self.capture.scheduler.add(paced, Pacing::Asked, now);
        let offscreen = (!rides).then(OffscreenKey::new);
        let number = self.capture.next_id;
        self.capture.next_id += 1;
        let process = ClientProcess::of(client, &self.display);
        let log = LoggedSession::start(number, process, key.kind(), sink);
        Held {
            session,
            client: client.map(Client::id),
            id: number,
            key,
            scale,
            sink: CopySink::new(id, cursor, self.source_transform(key)),
            offscreen,
            seen: None,
            log,
            started: now,
            _captured: None,
        }
    }

    /// Whether kokeWM holds one more session of `client`. Past a cap it does not: the
    /// session the caller drops is stopped (as one of a source without a key), and the log
    /// tells it once for the client's connection.
    fn room_for_session(&self, client: Option<&Client>) -> bool {
        let id = client.map(Client::id);
        let Err(over) = self.capture.room_for(id.as_ref()) else {
            return true;
        };
        if let Some(id) = &id
            && first_warning_of(id, &self.display, ClientWarning::CaptureSessions)
        {
            tracing::warn!(
                pid = %ClientProcess::pid_of(id, &self.display)
                    .map_or_else(|| "unknown".to_owned(), |pid| pid.to_string()),
                %over,
                "a capture session is stopped: past the capture sessions' cap"
            );
        }
        false
    }

    /// Something shown changed: the captures' offscreens may have something new to draw.
    pub(super) fn capture_changed(&mut self) {
        self.capture.changed();
    }

    /// The wait of a frame into `buffer` for its pending readers and writers (a client's
    /// dmabuf's), handed to the loop (`app::deferred`); `None` if none is pending or the
    /// buffer is no dmabuf. An error if the wait cannot be made.
    fn buffer_wait(&mut self, buffer: &WlBuffer) -> std::io::Result<Option<DestWaitHandle>> {
        #[cfg(test)]
        let made = match &self.capture.hold {
            Some(fd) => {
                use std::os::fd::AsFd as _;
                self.capture.dest_waits.for_fds(&[fd.as_fd()])?
            }
            None => self.dmabuf_wait(buffer)?,
        };
        #[cfg(not(test))]
        let made = self.dmabuf_wait(buffer)?;
        Ok(made.map(|(handle, wait)| {
            // The waits of frames gone already are not registered.
            self.deferred.capture_waits.retain(|w| !w.is_given_up());
            self.deferred.capture_waits.push(wait);
            handle
        }))
    }

    /// The wait of a frame into `buffer`, if it is a dmabuf with pending users.
    fn dmabuf_wait(
        &mut self,
        buffer: &WlBuffer,
    ) -> std::io::Result<Option<(DestWaitHandle, DestWait)>> {
        match buffer_type(buffer) {
            Some(BufferType::Dma) => match get_dmabuf(buffer) {
                Ok(dmabuf) => self.capture.dest_waits.for_dmabuf(dmabuf),
                Err(_) => Ok(None),
            },
            _ => Ok(None),
        }
    }

    /// The wait `id` of a frame for its buffer ended: the frame may ride (an output draws,
    /// an offscreen counts it as a change).
    pub(crate) fn capture_dest_ready(&mut self, id: DestWaitId) {
        let ready = self
            .capture
            .sessions
            .iter_mut()
            .any(|held| held.sink.dest_ready(id))
            || self
                .capture
                .cursor_sessions
                .iter_mut()
                .any(|held| held.sink.dest_ready(id))
            || self.capture.screencopy.dest_ready(id);
        if ready {
            self.redraw_capture();
        }
    }

    /// The wait `id` of a frame for its buffer could not be registered with the loop: the
    /// frame fails (`unknown`).
    pub(crate) fn capture_dest_unwaitable(&mut self, id: DestWaitId) {
        let failed = self
            .capture
            .sessions
            .iter_mut()
            .any(|held| held.sink.dest_unwaitable(id))
            || self
                .capture
                .cursor_sessions
                .iter_mut()
                .any(|held| held.sink.dest_unwaitable(id))
            || self.capture.screencopy.dest_unwaitable(id);
        if failed {
            tracing::warn!("a capture frame failed: it cannot wait for its buffer");
        }
    }

    /// Makes every capture frame from now on wait until `fd` is readable (none with
    /// `None`), as a frame into a dmabuf waits for its buffer's fences (L2 has no dmabuf
    /// frames: no render node).
    #[cfg(test)]
    pub(crate) fn hold_capture_frames_on(&mut self, fd: Option<std::os::fd::OwnedFd>) {
        self.capture.hold = fd;
    }

    /// How many capture frames wait for their buffers.
    #[cfg(test)]
    pub(crate) fn capture_frames_waiting_for_buffers(&self) -> usize {
        let sessions = self.capture.sessions.iter().map(|h| &h.sink);
        let cursors = self.capture.cursor_sessions.iter().map(|h| &h.sink);
        sessions
            .chain(cursors)
            .filter(|sink| sink.waits_for_its_buffer())
            .count()
    }
}

/// Follows `sink`'s answers and completions: when a frame was drawn the scheduler counts
/// it taken; a frame no frame drew is asked again, and its offscreen draws again; so
/// does the next frame after one refused at another size than the source's now (`size`: a
/// resize, a reload of what a window's share shows; judgment-log 144.7). A refusal at the
/// source's size waits for a change, as before.
fn follow_sink(
    scheduler: &mut CaptureScheduler<Paced>,
    sink: &mut CopySink,
    (seen, size): (&mut Option<u64>, Option<Size<i32, Framebuffer>>),
    now: koke_time::MonoTime,
) -> copy_sink::Followed {
    let followed = sink.follow(now);
    if let Some(at) = followed.drawn {
        scheduler.taken(sink.id, at);
    }
    let resized = (followed.refused).is_some_and(|was| size.is_some_and(|now| now != was));
    if followed.again || resized {
        *seen = None;
    }
    followed
}

/// Why `held`'s offscreen is to draw a frame, if it is: its sink is `due` (the due sinks by id),
/// and forced or something changed since it last asked (`changes` now).
fn is_to_draw<S>(due: &HashMap<SinkId, Due>, held: &Held<S>, changes: u64) -> Option<Due> {
    let due = *due.get(&held.sink.id)?;
    (due == Due::Always || held.seen != Some(changes)).then_some(due)
}

/// The frame of `held`'s offscreen to draw, of `(size, scale, content)` (with `frame`, a
/// window's frame it shows) encoded with `color`, if it is to draw one ([`is_to_draw`]).
fn offscreen_job<S>(
    due: &HashMap<SinkId, Due>,
    held: &mut Held<S>,
    (size, scale, content, frame): (
        Size<i32, Framebuffer>,
        Scale120,
        CaptureContent,
        Option<CaptureFrame>,
    ),
    (changes, color, shown): (u64, CaptureColor, Option<ShownFrame>),
    now: koke_time::MonoTime,
) -> Option<OffscreenCapture> {
    let key = held.offscreen.clone()?;
    let due = is_to_draw(due, held, changes)?;
    let capture = held.sink.ride(now, due == Due::Always, color, shown)?;
    held.seen = Some(changes);
    Some(OffscreenCapture {
        key,
        size,
        scale,
        content,
        frame,
        captures: vec![capture],
    })
}

impl ImageCaptureSourceHandler for State {}

impl OutputCaptureSourceHandler for State {
    fn output_capture_source_state(&mut self) -> &mut OutputCaptureSourceState {
        &mut self.capture.output_sources
    }

    fn output_source_created(&mut self, source: ImageCaptureSource, output: &Output) {
        if let Some((id, _)) = self
            .outputs
            .iter()
            .find(|(_, entry)| entry.output == *output)
        {
            source
                .user_data()
                .insert_if_missing(|| SourceKey::Output(id));
        }
    }
}

impl ToplevelCaptureSourceHandler for State {
    fn toplevel_capture_source_state(&mut self) -> &mut ToplevelCaptureSourceState {
        &mut self.capture.toplevel_sources
    }

    fn toplevel_source_created(
        &mut self,
        source: ImageCaptureSource,
        toplevel: ForeignToplevelHandle,
    ) {
        if let Some(&id) = toplevel.user_data().get::<ExportId>() {
            source
                .user_data()
                .insert_if_missing(|| SourceKey::Toplevel(id));
        }
    }
}

impl ImageCopyCaptureHandler for State {
    fn image_copy_capture_state(&mut self) -> &mut ImageCopyCaptureState {
        &mut self.capture.copy
    }

    fn capture_constraints(&mut self, source: &ImageCaptureSource) -> Option<BufferConstraints> {
        let size = self.source_size(key_of(source)?, None)?;
        Some(self.capture.constraints(smithay_size(size)))
    }

    fn cursor_capture_constraints(
        &mut self,
        source: &ImageCaptureSource,
        _pointer: &WlPointer,
    ) -> Option<BufferConstraints> {
        let size = self.cursor_size(key_of(source)?, None)?;
        Some(self.capture.constraints(smithay_size(size)))
    }

    fn new_session(&mut self, session: Session) {
        let Some(key) = key_of(&session.source()) else {
            return;
        };
        let client = session.client();
        if !self.room_for_session(client.as_ref()) {
            return;
        }
        // A toplevel's offscreen has no cursor tile: its frames show no cursor.
        let cursor = match key {
            SourceKey::Output(_) if session.draw_cursor() => CursorMode::Embedded,
            SourceKey::Output(_) | SourceKey::Toplevel(_) => CursorMode::Hidden,
        };
        self.capture.count(session.user_data());
        let mut held = self.hold(session, client.as_ref(), key, cursor, "image-copy");
        held._captured = self.capture.captured.mark(key, held.scale);
        self.capture.sessions.push(held);
        if let Some(window) = self.source_window(key) {
            self.pace_window(window);
        }
    }

    fn new_cursor_session(&mut self, session: CursorSession) {
        let Some(key) = key_of(&session.source()) else {
            return;
        };
        let client = session.client();
        if !self.room_for_session(client.as_ref()) {
            return;
        }
        self.capture.count(session.user_data());
        let held = self.hold(
            session,
            client.as_ref(),
            key,
            CursorMode::Metadata,
            "image-copy-cursor",
        );
        self.tell_cursor(&held.session, held.key, held.scale);
        self.capture.cursor_sessions.push(held);
    }

    fn frame(&mut self, session: &SessionRef, frame: Frame) {
        let Some(index) = self
            .capture
            .sessions
            .iter()
            .position(|h| h.session == *session)
        else {
            frame.fail(CaptureFailureReason::Stopped);
            return;
        };
        let (key, scale) = (
            self.capture.sessions[index].key,
            self.capture.sessions[index].scale,
        );
        let size = self.source_size(key, scale);
        let asked = match self.asked_frame(size, &frame) {
            Ok(asked) => asked,
            Err(reason) => {
                tracing::debug!(?key, ?reason, "a capture frame's buffer is refused");
                frame.fail(reason);
                return;
            }
        };
        let until = match self.buffer_wait(&asked.buffer) {
            Ok(until) => until,
            Err(e) => {
                tracing::warn!(%e, "a capture frame cannot wait for its buffer; it fails");
                frame.fail(CaptureFailureReason::Unknown);
                return;
            }
        };
        let held = &mut self.capture.sessions[index];
        if wait(
            &self.capture.census,
            &mut self.capture.scheduler,
            held,
            frame,
            (asked, until),
        ) {
            // An output's next frame carries it (or an encode of its scene as it is, when
            // the scene did not change); an offscreen draws it at the end of the iteration.
            if let SourceKey::Output(_) = key {
                self.redraw_capture();
            }
        }
    }

    fn cursor_frame(&mut self, session: &CursorSessionRef, frame: Frame) {
        let Some(index) = self
            .capture
            .cursor_sessions
            .iter()
            .position(|h| h.session == *session)
        else {
            frame.fail(CaptureFailureReason::Stopped);
            return;
        };
        let (key, scale) = (
            self.capture.cursor_sessions[index].key,
            self.capture.cursor_sessions[index].scale,
        );
        let size = self.cursor_size(key, scale);
        let asked = match self.asked_frame(size, &frame) {
            Ok(asked) => asked,
            Err(reason) => {
                tracing::debug!(?key, ?reason, "a cursor frame's buffer is refused");
                frame.fail(reason);
                return;
            }
        };
        let until = match self.buffer_wait(&asked.buffer) {
            Ok(until) => until,
            Err(e) => {
                tracing::warn!(%e, "a cursor frame cannot wait for its buffer; it fails");
                frame.fail(CaptureFailureReason::Unknown);
                return;
            }
        };
        let held = &mut self.capture.cursor_sessions[index];
        wait(
            &self.capture.census,
            &mut self.capture.scheduler,
            held,
            frame,
            (asked, until),
        );
    }

    fn frame_aborted(&mut self, frame: FrameRef) {
        for held in &mut self.capture.sessions {
            held.sink.abort(&frame);
        }
        for held in &mut self.capture.cursor_sessions {
            held.sink.abort(&frame);
        }
    }

    fn session_destroyed(&mut self, session: SessionRef) {
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.capture.sessions)
            .into_iter()
            .partition(|h| h.session == session);
        self.capture.sessions = kept;
        for held in gone {
            self.capture.scheduler.remove(held.sink.id);
            let window = self.source_window(held.key);
            drop(held);
            if let Some(window) = window {
                self.pace_window(window);
            }
        }
        self.capture.copy.cleanup();
    }

    fn cursor_session_destroyed(&mut self, session: CursorSessionRef) {
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.capture.cursor_sessions)
            .into_iter()
            .partition(|h| h.session == session);
        self.capture.cursor_sessions = kept;
        for held in gone {
            self.capture.scheduler.remove(held.sink.id);
        }
        self.capture.copy.cleanup();
    }
}

/// Puts `frame`, which asks for `asked` once `until` (its buffer's pending users) ended, in
/// `held`'s sink to wait for its drawing (counted in `census` until it ends), and asks the
/// scheduler for it. False if its buffer cannot be drawn into (it failed). A dmabuf is
/// written without the GPU waiting for its users: the frame waited for them (`until`).
fn wait<S>(
    census: &Census,
    scheduler: &mut CaptureScheduler<Paced>,
    held: &mut Held<S>,
    frame: Frame,
    (asked, until): (AskedFrame, Option<DestWaitHandle>),
) -> bool {
    let AskedFrame {
        buffer,
        size,
        damage,
    } = asked;
    let dest = match buffer_type(&buffer) {
        Some(BufferType::Dma) => match get_dmabuf(&buffer) {
            Ok(dmabuf) => CaptureDest::AwaitedDmabuf(dmabuf.clone()),
            Err(_) => {
                frame.fail(CaptureFailureReason::BufferConstraints);
                return false;
            }
        },
        _ => CaptureDest::Shm {
            buffer,
            image: held.sink.image_key(),
            crop: None,
        },
    };
    let tracked = census.track(CAPTURE_FRAMES);
    held.sink.wait(frame, dest, size, damage, tracked, until);
    scheduler.ask(held.sink.id);
    true
}

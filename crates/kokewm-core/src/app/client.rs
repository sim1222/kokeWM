// SPDX-License-Identifier: GPL-3.0-or-later
//! Per-client data, dropped by wayland-server once the client is gone.

mod caps;
mod fences;
mod process;
mod user_serials;

use std::io;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use koke_resource::census::{Census, Tracked};
use rustix::pipe::{PipeFlags, pipe_with};
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DisplayHandle, Resource};
use smithay::utils::Serial;
use smithay::wayland::compositor::CompositorClientState;

use super::census_keys::CLIENTS;
use super::dmabuf::rejection::RejectionKind;
pub(crate) use caps::ClientCaps;
#[cfg(test)]
pub(crate) use caps::gated;
#[cfg(test)]
pub(crate) use fences::{MAX_CLIENT_COMMITS_WHILE_WAITING, MAX_TREE_COMMITS_WHILE_WAITING};
pub(crate) use fences::{PendingFences, ReleaseFlag, TooManyCommitsWhileWaiting};
pub(crate) use process::ClientProcess;
pub(crate) use user_serials::UserAction;
use user_serials::UserSerials;

/// A client just added to the display.
pub(crate) struct AddedClient {
    pub(crate) id: ClientId,
    /// Readable once the client has disconnected.
    pub(crate) departure: OwnedFd,
}

pub(crate) struct ClientState {
    compositor: CompositorClientState,
    /// The privileged globals the client may see.
    caps: ClientCaps,
    /// The sandbox of a client of a security context.
    sandbox: Option<ClientSandbox>,
    departure: Departure,
    fences: Mutex<PendingFences>,
    user_serials: Mutex<UserSerials>,
    /// The kinds of dmabuf rejections the client's log line was written for
    /// ([`RejectionKind::bit`]).
    dmabuf_rejections_told: AtomicU32,
    /// The warnings told of the client's connection ([`ClientWarning::bit`]).
    warnings_told: AtomicU32,
    /// The client's pid as its socket's peer had it when it connected, for the log line of
    /// its end ([`ClientData::disconnected`]).
    pid: Option<u32>,
    /// Whether its end was told: the backend tells a client's end again when it is ended
    /// once more (a second protocol error after the first).
    end_told: AtomicBool,
    /// Whether it went ([`ClientData::disconnected`]).
    gone: AtomicBool,
    _tracked: Tracked,
}

/// The sandbox a client of a security context runs in (m3-plan R4), as the sandbox's
/// launcher named it when it made the context (`wp_security_context_v1`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ClientSandbox {
    /// The sandbox engine (`flatpak`).
    pub(crate) engine: Option<String>,
    /// The sandboxed application's id.
    pub(crate) app_id: Option<String>,
    /// Its instance's id.
    pub(crate) instance_id: Option<String>,
}

/// A pipe that becomes readable once the client has disconnected: event sources that act
/// for the client watch it to end with the client.
struct Departure {
    watched: OwnedFd,
    signalled: OwnedFd,
}

impl ClientState {
    /// The data of a client that holds no [`ClientCaps`].
    pub(crate) fn new(census: &Census) -> io::Result<Self> {
        let (watched, signalled) = pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK)?;
        Ok(Self {
            compositor: CompositorClientState::default(),
            caps: ClientCaps::NONE,
            sandbox: None,
            departure: Departure { watched, signalled },
            fences: Mutex::default(),
            user_serials: Mutex::default(),
            dmabuf_rejections_told: AtomicU32::new(0),
            warnings_told: AtomicU32::new(0),
            pid: None,
            end_told: AtomicBool::new(false),
            gone: AtomicBool::new(false),
            _tracked: census.track(CLIENTS),
        })
    }

    /// The same, for a client whose socket's peer is `pid`.
    pub(crate) fn with_pid(self, pid: Option<u32>) -> Self {
        Self { pid, ..self }
    }

    /// The same, for a client that holds `caps`.
    pub(crate) fn with_caps(self, caps: ClientCaps) -> Self {
        Self { caps, ..self }
    }

    /// The same, for a client of a security context made for `sandbox`: it holds
    /// [`ClientCaps::SANDBOXED`].
    pub(crate) fn sandboxed(self, sandbox: ClientSandbox) -> Self {
        Self {
            caps: ClientCaps::SANDBOXED,
            sandbox: Some(sandbox),
            ..self
        }
    }

    /// The sandbox of a client of a security context, `None` for any other client.
    pub(crate) fn sandbox(&self) -> Option<&ClientSandbox> {
        self.sandbox.as_ref()
    }

    pub(crate) fn compositor(&self) -> &CompositorClientState {
        &self.compositor
    }

    /// The privileged globals the client may see.
    pub(crate) fn caps(&self) -> ClientCaps {
        self.caps
    }

    /// A new fd that is readable once the client has disconnected (readable at once if it
    /// already has).
    pub(crate) fn watch_departure(&self) -> io::Result<OwnedFd> {
        self.departure.watched.try_clone()
    }

    /// True the first time a dmabuf of the client is rejected as `kind`: its WARN line is
    /// written once per client and kind (`app::dmabuf::rejection`).
    pub(crate) fn first_dmabuf_rejection(&self, kind: RejectionKind) -> bool {
        let bit = kind.bit();
        self.dmabuf_rejections_told.fetch_or(bit, Ordering::Relaxed) & bit == 0
    }

    /// True the first time `warning` is told of the client: its line is written once for
    /// the connection's life, however often what it warns of comes back.
    pub(crate) fn first_warning(&self, warning: ClientWarning) -> bool {
        let bit = warning.bit();
        self.warnings_told.fetch_or(bit, Ordering::Relaxed) & bit == 0
    }

    /// Whether the client went: one ended outside dispatch stays in the display until a
    /// dispatch lets it go, and nothing of it is to apply any more (`app::implicit_sync`).
    pub(crate) fn is_gone(&self) -> bool {
        self.gone.load(Ordering::Relaxed)
    }

    /// The client's pending waits for dmabuf fences.
    pub(crate) fn pending_fences(&self) -> MutexGuard<'_, PendingFences> {
        self.fences.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The serials of the latest input events the client got.
    fn user_serials(&self) -> MutexGuard<'_, UserSerials> {
        self.user_serials
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// A warning kokeWM's log tells of a client once for its connection (judgment-log 145, the
/// user's Q3): what it warns of may end and come back, as the count of what the client holds
/// falls to 0 and rises again.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum ClientWarning {
    /// It holds half a cap of its dmabuf wl_buffers (`app::dmabuf`).
    DmabufHalfCap,
    /// It holds many unfinished image description creators (`app::color`).
    ManyColorCreators,
    /// A capture session of its was stopped past a cap (`app::capture`).
    CaptureSessions,
}

impl ClientWarning {
    fn bit(self) -> u32 {
        match self {
            Self::DmabufHalfCap => 1,
            Self::ManyColorCreators => 2,
            Self::CaptureSessions => 4,
        }
    }
}

/// Whether `warning` is to be told of the client `id` on `display`: the first time for its
/// connection; never for a client gone.
pub(crate) fn first_warning_of(
    id: &ClientId,
    display: &DisplayHandle,
    warning: ClientWarning,
) -> bool {
    display
        .backend_handle()
        .get_client_data(id.clone())
        .ok()
        .is_some_and(|data| {
            data.downcast_ref::<ClientState>()
                .is_some_and(|state| state.first_warning(warning))
        })
}

/// The sandbox of `client`, if it is a client of a security context.
pub(crate) fn sandbox_of(client: &Client) -> Option<ClientSandbox> {
    client
        .get_data::<ClientState>()
        .and_then(|state| state.sandbox().cloned())
}

/// Records that the client of `surface` got `action`, numbered `serial`.
pub(crate) fn note_user_action(surface: &WlSurface, action: UserAction, serial: Serial) {
    if let Some(client) = surface.client()
        && let Some(state) = client.get_data::<ClientState>()
    {
        state.user_serials().note(action, serial);
    }
}

pub(super) fn user_serial(id: &ClientId, display: &DisplayHandle, serial: Serial) -> bool {
    display
        .backend_handle()
        .get_client_data(id.clone())
        .ok()
        .is_some_and(|data| {
            data.downcast_ref::<ClientState>()
                .is_some_and(|state| state.user_serials().knows(serial))
        })
}

/// Whether `serial` numbers an input event the client of `surface` got, the latest of its
/// kind ([`UserAction`]): what a request on a user action (a popup's grab) must name.
pub(crate) fn got_user_action(surface: &WlSurface, serial: Serial) -> bool {
    surface.client().is_some_and(|client| {
        client
            .get_data::<ClientState>()
            .is_some_and(|state| state.user_serials().knows(serial))
    })
}

impl ClientData for ClientState {
    /// The client went. One ended by a protocol error is told once by its pid, the interface
    /// and the code, never the message (judgment-log 135.7): kokeWM's own errors also log
    /// their reason, but the backend's (the fds of a request lost at the open-file limit, a
    /// request without its fd) only reach the log here.
    fn disconnected(&self, _: ClientId, reason: DisconnectReason) {
        self.gone.store(true, Ordering::Relaxed);
        if let DisconnectReason::ProtocolError(error) = &reason
            && !self.end_told.swap(true, Ordering::Relaxed)
        {
            tracing::warn!(
                pid = %self.pid.map_or_else(|| "unknown".to_owned(), |pid| pid.to_string()),
                interface = %error.object_interface,
                code = error.code,
                "a client was ended by a protocol error"
            );
        }
        if let Err(e) = rustix::io::write(&self.departure.signalled, &[0]) {
            tracing::warn!(%e, "cannot signal a client's departure");
        }
    }
}

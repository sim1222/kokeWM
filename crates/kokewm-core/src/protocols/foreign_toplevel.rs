// SPDX-License-Identifier: GPL-3.0-or-later
//! wlr-foreign-toplevel-management, version 3, as kokeWM serves it (m6-plan 4.4, 4.4a;
//! ADR-030 decisions 1, 2, 5, 8, 9, 11): taskbars and docks are told the toplevels and ask
//! things of them. Smithay serves no part of it. This module speaks the protocol: the
//! objects' lifetimes, the events each version may be told, and the errors; what a taskbar
//! is told, and what its requests do, are the handler's ([`ForeignToplevelHandler`]).
//!
//! - A bound manager is handed to the handler, which tells it every toplevel
//!   ([`ToplevelManager::new_handle`]). `stop` is answered with `finished` in the same
//!   dispatch; the manager then makes no new handle, and the handles it made live on.
//! - A handle is Live until the handler closes it ([`ToplevelHandle::closed`]); its requests
//!   are then ignored, `set_rectangle`'s `invalid_rectangle` too (Inert). A destroyed
//!   handle is told to the handler whatever its state.
//! - The events newer than a handle's version are not sent: `parent` (3) and the
//!   fullscreen value of `state` (2). The requests newer than the version are refused by the
//!   backend before they reach this module.

#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use smithay::reexports::wayland_protocols_wlr::foreign_toplevel::v1::server::zwlr_foreign_toplevel_handle_v1::{
    self, ZwlrForeignToplevelHandleV1,
};
use smithay::reexports::wayland_protocols_wlr::foreign_toplevel::v1::server::zwlr_foreign_toplevel_manager_v1::{
    self, ZwlrForeignToplevelManagerV1,
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use smithay::wayland::{Dispatch2, GlobalDispatch2};

/// The version of the global: 2 adds fullscreen, 3 the parent.
pub(crate) const VERSION: u32 = 3;

/// The first version whose `state` tells fullscreen (the enum entry's `since`).
const FULLSCREEN_SINCE: u32 = 2;

/// The values of the `state` array (the XML's `state` enum).
const MAXIMIZED: u32 = 0;
const MINIMIZED: u32 = 1;
const ACTIVATED: u32 = 2;
const FULLSCREEN: u32 = 3;

/// Identifies one bound manager for as long as it lives (never reused).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct ManagerId(u64);

/// Identifies one handle for as long as it lives (never reused).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct HandleId(u64);

/// A toplevel's state as a handle's `state` event tells it.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HandleState {
    pub(crate) maximized: bool,
    pub(crate) minimized: bool,
    pub(crate) activated: bool,
    /// Told from version 2 on.
    pub(crate) fullscreen: bool,
}

impl HandleState {
    /// The `state` array a handle of `version` is told: native-endian u32 values in the
    /// enum's order.
    fn encode(self, version: u32) -> Vec<u8> {
        [
            (self.maximized, MAXIMIZED),
            (self.minimized, MINIMIZED),
            (self.activated, ACTIVATED),
            (self.fullscreen && version >= FULLSCREEN_SINCE, FULLSCREEN),
        ]
        .into_iter()
        .filter(|&(on, _)| on)
        .flat_map(|(_, value)| value.to_ne_bytes())
        .collect()
    }
}

/// A rectangle of a surface, in its surface-local coordinates.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct SurfaceRect {
    pub(crate) x: i32,
    pub(crate) y: i32,
    /// At least 0.
    pub(crate) width: i32,
    /// At least 0.
    pub(crate) height: i32,
}

/// What a taskbar asks of a toplevel through its handle.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ToplevelRequest {
    /// Activate on the user seat.
    Activate,
    Close,
    SetMinimized(bool),
    SetMaximized(bool),
    /// `set_fullscreen` (on `output`, if it names one) or `unset_fullscreen`.
    SetFullscreen {
        fullscreen: bool,
        output: Option<WlOutput>,
    },
    /// `set_rectangle`: where the taskbar shows the toplevel on `surface`; `None` removes it
    /// (width = height = 0).
    SetRectangle {
        surface: WlSurface,
        rect: Option<SurfaceRect>,
    },
}

/// What the compositor does with wlr-foreign-toplevel's managers and handles.
pub(crate) trait ForeignToplevelHandler: super::UserSeat {
    /// A client bound `manager`: it is to be told every toplevel.
    fn toplevel_manager_bound(&mut self, manager: ToplevelManager);

    /// Manager `id` is gone (stopped, or with its client): it makes no new handle. Its
    /// handles live on.
    fn toplevel_manager_gone(&mut self, id: ManagerId);

    /// A Live handle asks `request` of its toplevel.
    fn toplevel_request(&mut self, handle: HandleId, request: ToplevelRequest);

    /// Handle `id` is destroyed (by its client, or with it), Live or Inert.
    fn toplevel_handle_gone(&mut self, id: HandleId);
}

/// Creates the `zwlr_foreign_toplevel_manager_v1` global on `display`, for the clients
/// `can_view` lets see it.
pub(crate) fn create_global<D>(
    display: &DisplayHandle,
    can_view: impl Fn(&Client) -> bool + Send + Sync + 'static,
) -> GlobalId
where
    D: GlobalDispatch<ZwlrForeignToplevelManagerV1, ManagerGlobal> + 'static,
{
    display.create_global::<D, ZwlrForeignToplevelManagerV1, _>(
        VERSION,
        ManagerGlobal {
            can_view: Box::new(can_view),
            next: Arc::default(),
        },
    )
}

/// The global's data: who may see it, and where the ids of its objects come from.
pub(crate) struct ManagerGlobal {
    can_view: Box<dyn Fn(&Client) -> bool + Send + Sync>,
    next: Arc<AtomicU64>,
}

/// A bound manager's data.
#[derive(Debug)]
pub(crate) struct ManagerData {
    id: ManagerId,
}

/// A handle's data.
#[derive(Debug)]
pub(crate) struct HandleData {
    id: HandleId,
    /// Closed: its requests are ignored.
    inert: AtomicBool,
}

/// A bound manager, as the handler tells it the toplevels.
#[derive(Clone, Debug)]
pub(crate) struct ToplevelManager {
    id: ManagerId,
    resource: ZwlrForeignToplevelManagerV1,
    next: Arc<AtomicU64>,
}

impl ToplevelManager {
    pub(crate) fn id(&self) -> ManagerId {
        self.id
    }

    /// The version its client bound.
    pub(crate) fn version(&self) -> u32 {
        self.resource.version()
    }

    /// Its client, while it is connected.
    pub(crate) fn client(&self) -> Option<Client> {
        self.resource.client()
    }

    /// Makes a new handle and tells the manager of it (`toplevel`); `None` once the manager
    /// is gone. The handle is then to be told the toplevel and `done`.
    pub(crate) fn new_handle<D>(&self, display: &DisplayHandle) -> Option<ToplevelHandle>
    where
        D: Dispatch<ZwlrForeignToplevelHandleV1, HandleData> + 'static,
    {
        if !self.resource.is_alive() {
            return None;
        }
        let client = self.resource.client()?;
        let id = HandleId(self.next.fetch_add(1, Ordering::Relaxed));
        let data = HandleData {
            id,
            inert: AtomicBool::new(false),
        };
        let resource = client
            .create_resource::<ZwlrForeignToplevelHandleV1, _, D>(
                display,
                self.resource.version(),
                data,
            )
            .ok()?;
        self.resource.toplevel(&resource);
        Some(ToplevelHandle { id, resource })
    }
}

/// A handle of one toplevel, as the handler tells it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ToplevelHandle {
    id: HandleId,
    resource: ZwlrForeignToplevelHandleV1,
}

impl ToplevelHandle {
    pub(crate) fn id(&self) -> HandleId {
        self.id
    }

    /// Its client.
    pub(crate) fn client(&self) -> Option<Client> {
        self.resource.client()
    }

    /// Whether it is told the parent (version 3 on).
    pub(crate) fn tells_parent(&self) -> bool {
        self.resource.version() >= zwlr_foreign_toplevel_handle_v1::EVT_PARENT_SINCE
    }

    /// Whether its `state` tells fullscreen (version 2 on).
    pub(crate) fn tells_fullscreen(&self) -> bool {
        self.resource.version() >= FULLSCREEN_SINCE
    }

    pub(crate) fn title(&self, title: &str) {
        self.resource.title(title.to_owned());
    }

    pub(crate) fn app_id(&self, app_id: &str) {
        self.resource.app_id(app_id.to_owned());
    }

    /// `output_enter`, unless `output` is gone.
    pub(crate) fn output_enter(&self, output: &WlOutput) {
        if output.is_alive() {
            self.resource.output_enter(output);
        }
    }

    /// `output_leave`, unless `output` is gone.
    pub(crate) fn output_leave(&self, output: &WlOutput) {
        if output.is_alive() {
            self.resource.output_leave(output);
        }
    }

    pub(crate) fn state(&self, state: HandleState) {
        self.resource.state(state.encode(self.resource.version()));
    }

    /// `parent` (from version 3 on): `None`, or a parent that is gone, is null.
    pub(crate) fn parent(&self, parent: Option<&ToplevelHandle>) {
        if !self.tells_parent() {
            return;
        }
        let parent = parent.map(|p| &p.resource).filter(|p| p.is_alive());
        self.resource.parent(parent);
    }

    pub(crate) fn done(&self) {
        self.resource.done();
    }

    /// `closed`: the handle is Inert from now on.
    pub(crate) fn closed(&self) {
        if let Some(data) = self.resource.data::<HandleData>() {
            data.inert.store(true, Ordering::Relaxed);
        }
        self.resource.closed();
    }
}

impl<D> GlobalDispatch2<ZwlrForeignToplevelManagerV1, D> for ManagerGlobal
where
    D: Dispatch<ZwlrForeignToplevelManagerV1, ManagerData> + ForeignToplevelHandler + 'static,
{
    fn bind(
        &self,
        state: &mut D,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrForeignToplevelManagerV1>,
        data_init: &mut DataInit<'_, D>,
    ) {
        let id = ManagerId(self.next.fetch_add(1, Ordering::Relaxed));
        let resource = data_init.init(resource, ManagerData { id });
        state.toplevel_manager_bound(ToplevelManager {
            id,
            resource,
            next: self.next.clone(),
        });
    }

    fn can_view(&self, client: &Client) -> bool {
        (self.can_view)(client)
    }
}

impl<D> Dispatch2<ZwlrForeignToplevelManagerV1, D> for ManagerData
where
    D: ForeignToplevelHandler + 'static,
{
    fn request(
        &self,
        _state: &mut D,
        _client: &Client,
        resource: &ZwlrForeignToplevelManagerV1,
        request: zwlr_foreign_toplevel_manager_v1::Request,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, D>,
    ) {
        match request {
            // `finished` is the destructor: the manager is gone with it (`destroyed`).
            zwlr_foreign_toplevel_manager_v1::Request::Stop => resource.finished(),
            _ => unreachable!("zwlr_foreign_toplevel_manager_v1 has no other request"),
        }
    }

    fn destroyed(
        &self,
        state: &mut D,
        _client: ClientId,
        _resource: &ZwlrForeignToplevelManagerV1,
    ) {
        state.toplevel_manager_gone(self.id);
    }
}

impl<D> Dispatch2<ZwlrForeignToplevelHandleV1, D> for HandleData
where
    D: ForeignToplevelHandler + 'static,
{
    fn request(
        &self,
        state: &mut D,
        _client: &Client,
        resource: &ZwlrForeignToplevelHandleV1,
        request: zwlr_foreign_toplevel_handle_v1::Request,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, D>,
    ) {
        use zwlr_foreign_toplevel_handle_v1::Request as R;
        if self.inert.load(Ordering::Relaxed) {
            return;
        }
        let request = match request {
            R::Destroy => return,
            R::Activate { seat } if !state.user_seat(&seat) => return,
            R::Activate { .. } => ToplevelRequest::Activate,
            R::Close => ToplevelRequest::Close,
            R::SetMinimized => ToplevelRequest::SetMinimized(true),
            R::UnsetMinimized => ToplevelRequest::SetMinimized(false),
            R::SetMaximized => ToplevelRequest::SetMaximized(true),
            R::UnsetMaximized => ToplevelRequest::SetMaximized(false),
            R::SetFullscreen { output } => ToplevelRequest::SetFullscreen {
                fullscreen: true,
                output,
            },
            R::UnsetFullscreen => ToplevelRequest::SetFullscreen {
                fullscreen: false,
                output: None,
            },
            R::SetRectangle {
                surface,
                x,
                y,
                width,
                height,
            } => {
                if width < 0 || height < 0 {
                    resource.post_error(
                        zwlr_foreign_toplevel_handle_v1::Error::InvalidRectangle,
                        "a rectangle of a negative size",
                    );
                    return;
                }
                let rect = (width, height) != (0, 0);
                ToplevelRequest::SetRectangle {
                    surface,
                    rect: rect.then_some(SurfaceRect {
                        x,
                        y,
                        width,
                        height,
                    }),
                }
            }
            _ => unreachable!("zwlr_foreign_toplevel_handle_v1 has no other request"),
        };
        state.toplevel_request(self.id, request);
    }

    fn destroyed(&self, state: &mut D, _client: ClientId, _resource: &ZwlrForeignToplevelHandleV1) {
        state.toplevel_handle_gone(self.id);
    }
}

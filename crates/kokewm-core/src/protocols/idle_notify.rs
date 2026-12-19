// SPDX-License-Identifier: GPL-3.0-or-later
//! ext-idle-notify-v1, version 2, as kokeWM serves it (m2-plan 3.30): Smithay's needs the
//! event loop's data to be the display's state, which kokeWM's are not. This module only
//! speaks the protocol: it hands each notification a client asks for to the handler, and
//! the handler decides when it is idle ([`IdleNotification::idled`] and
//! [`IdleNotification::resumed`]).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New,
};
use smithay::wayland::{Dispatch2, GlobalDispatch2};
use wayland_protocols::ext::idle_notify::v1::server::ext_idle_notification_v1::{
    self, ExtIdleNotificationV1,
};
use wayland_protocols::ext::idle_notify::v1::server::ext_idle_notifier_v1::{
    self, ExtIdleNotifierV1,
};

/// The version of the global: 2 adds the notifications that ignore idle inhibitors.
const VERSION: u32 = 2;

/// Identifies one notification for as long as it lives (never reused).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct IdleNotificationId(u64);

/// What counts as activity for a notification.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum IdleKind {
    /// Input, and no idle inhibitor may count (`get_idle_notification`).
    Inhibitable,
    /// Input alone; idle inhibitors are ignored (`get_input_idle_notification`).
    InputOnly,
}

/// A notification a client asked for.
#[derive(Clone, Debug)]
pub(crate) struct IdleNotification {
    id: IdleNotificationId,
    resource: ExtIdleNotificationV1,
}

impl IdleNotification {
    pub(crate) fn id(&self) -> IdleNotificationId {
        self.id
    }

    /// Tells the client the seat is idle (`idled`).
    pub(crate) fn idled(&self) {
        self.resource.idled();
    }

    /// Tells the client the seat is active again (`resumed`).
    pub(crate) fn resumed(&self) {
        self.resource.resumed();
    }
}

/// What the compositor does with the notifications clients ask for.
pub(crate) trait IdleNotifyHandler: super::UserSeat {
    /// A client wants to know when the seat has been idle for `timeout`, by `kind`.
    fn new_idle_notification(
        &mut self,
        notification: IdleNotification,
        timeout: Duration,
        kind: IdleKind,
    );

    /// Notification `id` is gone (destroyed, or with its client).
    fn idle_notification_gone(&mut self, id: IdleNotificationId);
}

/// Creates the `ext_idle_notifier_v1` global on `display`, for every client.
pub(crate) fn create_global<D>(display: &DisplayHandle) -> GlobalId
where
    D: GlobalDispatch<ExtIdleNotifierV1, NotifierGlobal> + 'static,
{
    display.create_global::<D, ExtIdleNotifierV1, _>(VERSION, NotifierGlobal::default())
}

/// The global's data: where the ids of the notifications come from.
#[derive(Debug, Default)]
pub(crate) struct NotifierGlobal {
    next: Arc<AtomicU64>,
}

/// A bound notifier's data.
#[derive(Debug)]
pub(crate) struct Notifier {
    next: Arc<AtomicU64>,
}

/// A notification's data.
#[derive(Debug)]
pub(crate) struct NotificationData {
    id: IdleNotificationId,
}

impl<D> GlobalDispatch2<ExtIdleNotifierV1, D> for NotifierGlobal
where
    D: Dispatch<ExtIdleNotifierV1, Notifier> + 'static,
{
    fn bind(
        &self,
        _state: &mut D,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtIdleNotifierV1>,
        data_init: &mut DataInit<'_, D>,
    ) {
        data_init.init(
            resource,
            Notifier {
                next: self.next.clone(),
            },
        );
    }
}

impl<D> Dispatch2<ExtIdleNotifierV1, D> for Notifier
where
    D: Dispatch<ExtIdleNotificationV1, NotificationData> + IdleNotifyHandler + 'static,
{
    fn request(
        &self,
        state: &mut D,
        _client: &Client,
        _resource: &ExtIdleNotifierV1,
        request: ext_idle_notifier_v1::Request,
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        let (id, timeout, kind, seat) = match request {
            ext_idle_notifier_v1::Request::GetIdleNotification { id, timeout, seat } => {
                (id, timeout, IdleKind::Inhibitable, seat)
            }
            ext_idle_notifier_v1::Request::GetInputIdleNotification { id, timeout, seat } => {
                (id, timeout, IdleKind::InputOnly, seat)
            }
            ext_idle_notifier_v1::Request::Destroy => return,
            _ => unreachable!("ext_idle_notifier_v1 has no other request"),
        };
        let key = IdleNotificationId(self.next.fetch_add(1, Ordering::Relaxed));
        let resource = data_init.init(id, NotificationData { id: key });
        if !state.user_seat(&seat) {
            return;
        }
        state.new_idle_notification(
            IdleNotification { id: key, resource },
            Duration::from_millis(u64::from(timeout)),
            kind,
        );
    }
}

impl<D> Dispatch2<ExtIdleNotificationV1, D> for NotificationData
where
    D: IdleNotifyHandler + 'static,
{
    fn request(
        &self,
        _state: &mut D,
        _client: &Client,
        _resource: &ExtIdleNotificationV1,
        request: ext_idle_notification_v1::Request,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, D>,
    ) {
        match request {
            ext_idle_notification_v1::Request::Destroy => {}
            _ => unreachable!("ext_idle_notification_v1 has no other request"),
        }
    }

    fn destroyed(&self, state: &mut D, _client: ClientId, _resource: &ExtIdleNotificationV1) {
        state.idle_notification_gone(self.id);
    }
}

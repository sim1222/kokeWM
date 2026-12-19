// SPDX-License-Identifier: GPL-3.0-or-later
//! xdg_wm_base handling: the toplevels' requests here, the popups' in `app::popups`.
//!
//! A toplevel's requests for a size mode, to be minimized, and to be moved or resized go the
//! ways of `app::arrange` and `app::interactive`.

use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::utils::Serial;
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
};

use super::State;
use crate::wm::interactive::{Interaction, ResizeEdges};
use crate::wm::ops::WindowMode;

impl XdgShellHandler for State {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.globals.shell.xdg_shell
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        self.register_toplevel(surface);
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        if let Some(id) = self.window_of(surface.wl_surface())
            && (self.windows.is_mapped(id) || self.ui_paint.icons.follows(id))
        {
            self.refresh_window_icon(id, &surface);
        }
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        super::toplevel_icons::forget_role(&surface);
        self.foreign_toplevel_gone(surface.wl_surface());
        self.forget_toplevel(surface.wl_surface());
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        self.add_popup(surface, positioner);
    }

    fn grab(&mut self, surface: PopupSurface, seat: WlSeat, serial: Serial) {
        self.grab_popup(surface, &seat, serial);
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        self.reposition_popup(&surface, positioner, token);
    }

    fn popup_destroyed(&mut self, surface: PopupSurface) {
        self.forget_popup(&surface);
    }

    /// `set_parent`, or xdg-foreign's `set_parent_of` from another client, or the end of
    /// an export: the window manager knows the window's parent at once (not only from the
    /// toplevel's next commit), and the outputs draw a dialog right in front of its new
    /// parent (`wm::Stack`).
    fn parent_changed(&mut self, surface: ToplevelSurface) {
        if let Some(id) = self.window_of(surface.wl_surface())
            && self.windows.set_facts(id, self.client_facts(&surface)) == Ok(true)
        {
            self.redraw_scene();
        }
    }

    /// Fullscreen covers the output the client names, else the window's own, and follows
    /// later changes of the outputs. Every one of these requests is answered with a
    /// configure, as xdg-shell requires (Smithay's defaults send nothing, or answer even
    /// before the initial commit); before the initial commit, the configure that answers that
    /// commit carries the answer.
    fn fullscreen_request(&mut self, surface: ToplevelSurface, output: Option<WlOutput>) {
        self.ask_fullscreen_output(surface.wl_surface(), output.as_ref());
        self.client_set_mode(&surface, WindowMode::Fullscreen);
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.client_leave_mode(&surface, WindowMode::Fullscreen);
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        self.client_set_mode(&surface, WindowMode::Maximized);
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        self.client_leave_mode(&surface, WindowMode::Maximized);
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        self.client_minimize(surface.wl_surface());
    }

    fn move_request(&mut self, surface: ToplevelSurface, seat: WlSeat, serial: Serial) {
        if self.seat.seat.owns(&seat) {
            self.client_interactive(&surface, serial, Interaction::Move);
        }
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        seat: WlSeat,
        serial: Serial,
        edges: ResizeEdge,
    ) {
        if self.seat.seat.owns(&seat)
            && let Some(edges) = resize_edges(edges)
        {
            self.client_interactive(&surface, serial, Interaction::Resize(edges));
        }
    }
}

/// The edges an xdg resize request names; none for `none` or an unknown value.
fn resize_edges(edge: ResizeEdge) -> Option<ResizeEdges> {
    let (top, bottom, left, right) = match edge {
        ResizeEdge::Top => (true, false, false, false),
        ResizeEdge::Bottom => (false, true, false, false),
        ResizeEdge::Left => (false, false, true, false),
        ResizeEdge::Right => (false, false, false, true),
        ResizeEdge::TopLeft => (true, false, true, false),
        ResizeEdge::TopRight => (true, false, false, true),
        ResizeEdge::BottomLeft => (false, true, true, false),
        ResizeEdge::BottomRight => (false, true, false, true),
        _ => return None,
    };
    Some(ResizeEdges {
        left,
        right,
        top,
        bottom,
    })
}

#[cfg(all(test, feature = "testkit"))]
mod tests {
    use koke_geom::{GlobalLogical, OutputFrame, Point, Scale120, Size, Transform};

    use crate::testkit::client::{ClientToplevel, TestClient, ToplevelConfigure};
    use crate::testkit::fixture::Fixture;

    fn fullscreen(size: (i32, i32)) -> Option<ToplevelConfigure> {
        Some(ToplevelConfigure {
            size,
            fullscreen: true,
            maximized: false,
        })
    }

    /// Where the frontmost window is.
    fn front_loc(fixture: &Fixture) -> Point<f64, GlobalLogical> {
        fixture.state().scene_snapshot().windows[0].loc
    }

    /// The frame of an untransformed `mode` output at `scale` (a wire value) at the origin.
    fn frame(mode: (i32, i32), scale: u32) -> OutputFrame {
        OutputFrame::new(
            Point::new(0, 0),
            Size::new(mode.0, mode.1).expect("a valid size"),
            Scale120::from_wire(scale).expect("a valid scale"),
            Transform::Normal,
        )
        .expect("a valid frame")
    }

    /// Maps a toplevel, makes it fullscreen and acknowledges the fullscreen configure.
    fn map_fullscreen(fixture: &mut Fixture, client: &mut TestClient) -> ClientToplevel {
        let toplevel = fixture.map_toplevel(client).expect("a mapped toplevel");
        client.set_fullscreen(toplevel).expect("a request");
        fixture.roundtrip(client).expect("a roundtrip");
        client.ack_configure_and_attach(toplevel).expect("acked");
        fixture.roundtrip(client).expect("a roundtrip");
        toplevel
    }

    /// A fullscreen window covers its output once its client took the output's size (not
    /// at its old size in the output's corner before), and unfullscreen asks for the size it
    /// had, back where it was once the client took it (2026-11-16, Notes 4 and 3).
    #[test]
    fn a_fullscreen_window_covers_the_output_with_its_new_size_and_goes_back_after() {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        let toplevel = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        assert_eq!(
            front_loc(&fixture),
            Point::new(32.0, 32.0),
            "the policy's second step"
        );

        client.set_fullscreen(toplevel).expect("a request");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(client.last_configure(toplevel), fullscreen((1280, 800)));
        assert_eq!(
            front_loc(&fixture),
            Point::new(32.0, 32.0),
            "not moved before the client takes the size"
        );
        client.ack_configure_and_attach(toplevel).expect("acked");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(front_loc(&fixture), Point::new(0.0, 0.0));

        client.unset_fullscreen(toplevel).expect("a request");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert!(
            client.is_configured(toplevel),
            "unset_fullscreen is answered"
        );
        assert_eq!(
            client.last_configure(toplevel),
            Some(ToplevelConfigure {
                size: (64, 48),
                fullscreen: false,
                maximized: false
            }),
            "no fullscreen state, and the size it had"
        );
        assert_eq!(front_loc(&fixture), Point::new(0.0, 0.0));
        client.ack_configure_and_attach(toplevel).expect("acked");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(
            front_loc(&fixture),
            Point::new(32.0, 32.0),
            "back where it was"
        );
    }

    /// A fullscreen window follows the output: a new logical size, from a new mode or a
    /// new scale, is configured again. An output change that keeps the size sends nothing.
    #[test]
    fn a_fullscreen_window_is_configured_again_when_the_output_changes() {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = map_fullscreen(&mut fixture, &mut client);

        fixture.change_output(frame((1920, 1200), 120));
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(client.last_configure(toplevel), fullscreen((1920, 1200)));
        client.ack_configure_and_attach(toplevel).expect("acked");
        fixture.roundtrip(&mut client).expect("a roundtrip");

        fixture.change_output(frame((1920, 1200), 180));
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(
            client.last_configure(toplevel),
            fullscreen((1280, 800)),
            "1920x1200 at 1.5"
        );
        assert_eq!(
            client.output_scale(),
            Some(2),
            "the client is told the scale (1.5 rounded up) its size is for"
        );
        client.ack_configure_and_attach(toplevel).expect("acked");
        fixture.roundtrip(&mut client).expect("a roundtrip");

        fixture.change_output(frame((1920, 1200), 180));
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert!(
            !client.is_configured(toplevel),
            "the same logical size is not configured again"
        );
        assert_eq!(front_loc(&fixture), Point::new(0.0, 0.0));
    }

    /// An output change sends no configure to a window that is not fullscreen.
    #[test]
    fn an_output_change_leaves_other_windows_unconfigured() {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        // The window was configured as activated when it took the focus.
        client.ack_configure_and_attach(toplevel).expect("acked");
        fixture.roundtrip(&mut client).expect("a roundtrip");

        fixture.change_output(frame((1920, 1200), 120));
        fixture.roundtrip(&mut client).expect("a roundtrip");

        assert!(!client.is_configured(toplevel));
    }

    /// A fullscreen request before the initial commit is answered by the initial configure,
    /// which carries the fullscreen state and the size of the output at that commit.
    #[test]
    fn a_fullscreen_request_before_the_initial_commit_waits_for_the_initial_configure() {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = client.create_toplevel_without_commit().expect("a toplevel");
        client.set_fullscreen(toplevel).expect("a request");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert!(
            !client.is_configured(toplevel),
            "no configure before the commit"
        );

        fixture.change_output(frame((1920, 1200), 120));
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert!(
            !client.is_configured(toplevel),
            "nor after an output change"
        );

        client.commit(toplevel).expect("the initial commit");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(client.last_configure(toplevel), fullscreen((1920, 1200)));
    }

    /// Unfullscreen and unmaximize requests before the initial commit are answered by the
    /// initial configure too.
    #[test]
    fn requests_to_leave_a_state_before_the_initial_commit_wait_for_the_initial_configure() {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = client.create_toplevel_without_commit().expect("a toplevel");
        client.unset_fullscreen(toplevel).expect("a request");
        client.unset_maximized(toplevel).expect("a request");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert!(
            !client.is_configured(toplevel),
            "no configure before the commit"
        );

        client.commit(toplevel).expect("the initial commit");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(
            client.last_configure(toplevel),
            Some(ToplevelConfigure::default())
        );
    }

    /// A maximize request before the initial commit is answered by the initial configure
    /// too, which the policy maximizes (as the client asked): the usable part of the output.
    #[test]
    fn a_maximize_request_before_the_initial_commit_waits_for_the_initial_configure() {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = client.create_toplevel_without_commit().expect("a toplevel");
        client.set_maximized(toplevel).expect("a request");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert!(
            !client.is_configured(toplevel),
            "no configure before the commit"
        );

        client.commit(toplevel).expect("the initial commit");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(
            client.last_configure(toplevel),
            Some(ToplevelConfigure {
                size: (1280, 800),
                fullscreen: false,
                maximized: true
            })
        );
    }

    /// The fullscreen size is the output's logical size as its `OutputFrame` rounds it
    /// (ADR-012 decision 4): 345 px at scale 368/120 is 112.5 logical, so 113. Dividing by
    /// the scale as an f64 gives 112.49999999999999.
    #[test]
    fn the_fullscreen_size_is_the_output_frames_rounded_logical_size() {
        let mut fixture = Fixture::new().expect("a fixture");
        fixture.change_output(frame((345, 345), 368));
        let mut client = fixture.connect().expect("a client");
        let toplevel = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");

        client.set_fullscreen(toplevel).expect("a request");
        fixture.roundtrip(&mut client).expect("a roundtrip");

        assert_eq!(client.last_configure(toplevel), fullscreen((113, 113)));
    }
}

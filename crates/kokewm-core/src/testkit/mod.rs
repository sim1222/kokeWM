// SPDX-License-Identifier: GPL-3.0-or-later
//! Test support: a recording renderer and a fake GPU timeline it submits to, fakes of the
//! output seams, a fake host compositor, fakes of the TTY display target and elements for its
//! planes, a headless compositor fixture, a Wayland test client and the DRM timelines of its
//! explicit sync, the ledger of the effects' cycles, the state-transition and failure-point
//! tables of M5a with the tests that run their rows (`state_tables`), a TTY head's stats line
//! as kokeWM writes it for the e2e's check of the names its reports read (`stats_sample`),
//! the pinned lines of S11's writers their tests assert (`pinned_log`), the declared copy a
//! session left (`declared_copy`),
//! the known pattern of the WSI test client (`wsi_pattern`), the wire procedures of S11's
//! shell test client (`shell_client`), and the safety tools of tests
//! that start processes (an isolated sandbox with its private buses and PipeWire, the check
//! of the addresses a test hands out, and the guard in front of input injection into a host
//! compositor), and the run of a test alone in a process of its own (`own_process`) with
//! its fd table full (`fd_table`), and the run of every case of a test's table to its end
//! (`cases`), and a client of the EI sockets (`ei_client`).

pub use crate::vk_smithay::ycbcr_export::YcbcrExport;

pub mod addresses;
#[cfg(test)]
pub(crate) mod cases;
pub mod client;
#[cfg(test)]
pub(crate) mod color_ab;
#[cfg(test)]
pub(crate) mod combinations;
pub mod daemons;
pub mod declared_copy;
pub mod ei_client;
#[cfg(test)]
pub(crate) mod fake_capture;
#[cfg(test)]
pub(crate) mod fake_cast_stream;
#[cfg(test)]
pub(crate) mod fake_color_kms;
#[cfg(test)]
pub(crate) mod fake_cursor;
pub mod fake_gpu;
pub mod fake_host;
#[cfg(test)]
pub(crate) mod fake_leases;
#[cfg(test)]
pub(crate) mod fake_policy;
#[cfg(test)]
pub(crate) mod fake_scanout;
pub mod fake_scene;
#[cfg(test)]
pub(crate) mod fake_sleep;
#[cfg(test)]
pub(crate) mod fake_tty;
#[cfg(all(test, feature = "gpu-tests"))]
pub(crate) mod fake_udev;
pub mod fake_wl_host;
#[cfg(test)]
pub(crate) mod fd_table;
pub mod fixture;
#[cfg(feature = "gpu-tests")]
pub mod gpu_fixture;
pub mod host_input;
pub mod input_codes;
pub mod ledger;
#[cfg(test)]
pub(crate) mod locker;
#[cfg(test)]
pub(crate) mod log_capture;
pub mod memfd;
#[cfg(test)]
pub(crate) mod own_process;
#[cfg(test)]
pub(crate) mod paced_display;
#[cfg(test)]
pub(crate) mod pinned_log;
#[cfg(test)]
pub(crate) mod pipe;
pub mod recording;
#[cfg(test)]
pub(crate) mod resume_cycles;
pub mod sandbox;
#[cfg(test)]
pub(crate) mod scanout_elements;
pub mod shell_client;
#[cfg(test)]
pub(crate) mod state_tables;
pub mod stats_sample;
#[cfg(all(test, feature = "gpu-tests"))]
pub(crate) mod through_lut;
pub mod timeline;
#[cfg(test)]
pub(crate) mod tty_journal;
#[cfg(all(test, feature = "gpu-tests"))]
pub(crate) mod user_shaders;
#[cfg(all(test, feature = "gpu-tests"))]
pub(crate) mod validation_gate;
pub mod wsi_pattern;

/// The machine-wide GPU slot, for tests outside koke-gpu (the e2e fixture).
pub use koke_gpu::testing::GpuSlot;

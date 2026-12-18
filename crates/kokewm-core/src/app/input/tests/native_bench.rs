// SPDX-License-Identifier: GPL-3.0-or-later
//! cargo test -p kokewm-core --release --lib native_input_8khz -- --ignored --nocapture --test-threads=1
//! Synthetic timestamps only. Measure synchronous handle() through Smithay event enqueue.
//! Drain both Wayland streams outside the timer. No device, scheduling or display latency.
//! Baseline skips interception, physical tracking and agent hit checks in this module.
//! Ordinary desktop collection, seat locks and protocol work remain in both timings.
//! No allocator or lock instrumentation is installed.

use std::hint::black_box;
use std::time::Instant;

use super::{Fixture, InputEvent, Point, SeatEvent, TestClient, show_controls, two_windows};
use crate::app::agent::{Decision, Scope};
use crate::app::input::{Origin, control, handle, pointer};
use crate::input::constraint::{Gated, Motion, RelativeMotion};

const BATCH: usize = 64;
const WARMUP: usize = 16 * BATCH;
const N: usize = 16_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Baseline,
    Idle,
    Peer,
    Prompt,
    Presenting,
    Active,
}

struct Run {
    mode: Mode,
    f: Fixture,
    client: TestClient,
    samples: Vec<i64>,
    delivered: usize,
    panel_queries: usize,
    interceptions: usize,
}

impl Run {
    fn new(mode: Mode) -> Self {
        let (mut f, mut client, _, _) = two_windows();
        client.create_relative_pointer().unwrap();
        f.pointer_at(42., 42.);
        f.roundtrip(&mut client).unwrap();
        f.state_mut().input.control.bypass_motion_hooks = mode == Mode::Baseline;
        if !matches!(mode, Mode::Idle | Mode::Baseline) {
            let peer = f.state_mut().agent_connect(200).unwrap();
            if mode != Mode::Peer {
                f.state_mut().agent_propose(peer, Scope::Desktop).unwrap();
                show_controls(&mut f);
                if mode != Mode::Prompt {
                    let revision = f.state().agent_revision();
                    f.state_mut().agent_decide(revision, Decision::Allow);
                    if mode == Mode::Active {
                        show_controls(&mut f);
                    }
                    let status = f
                        .state_mut()
                        .agent_command(peer, serde_json::json!({"op":"status"}));
                    assert_eq!(
                        status["state"],
                        if mode == Mode::Active {
                            "active"
                        } else {
                            "presenting"
                        }
                    );
                }
            }
        }
        f.roundtrip(&mut client).unwrap();
        client.take_seat_events();
        Self {
            mode,
            f,
            client,
            samples: Vec::with_capacity(N),
            delivered: 0,
            panel_queries: 0,
            interceptions: 0,
        }
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "measure real processing time independently of the synthetic input clock"
    )]
    fn batch(&mut self, start: usize) {
        let state = self.f.state_mut();
        state.input.control.panel_queries.set(0);
        state.input.control.interceptions = 0;
        let before = self.client.relative_motions().len();
        for i in start..start + BATCH {
            let event = black_box(motion(i));
            let t = Instant::now();
            handle(state, event);
            let ns = t.elapsed().as_nanos() as i64;
            if i >= WARMUP {
                self.samples.push(ns);
            }
        }
        if start >= WARMUP {
            self.panel_queries += state.input.control.panel_queries.get();
            self.interceptions += state.input.control.interceptions;
        }
        self.f.roundtrip(&mut self.client).unwrap();
        let delivered = self
            .client
            .take_seat_events()
            .iter()
            .filter(|e| matches!(e, SeatEvent::Motion { .. }))
            .count();
        let blocked = matches!(self.mode, Mode::Presenting | Mode::Active);
        assert_eq!(
            delivered,
            if blocked { 0 } else { BATCH },
            "{:?}",
            self.mode
        );
        assert_eq!(self.client.relative_motions().len() - before, delivered);
        if start >= WARMUP {
            self.delivered += delivered;
        }
    }

    fn report(&self) {
        let c = &self.f.state().input.control;
        let (p50, p99) = percentiles(self.samples.clone());
        eprintln!(
            "{:?} handle ns/event p50={p50} p99={p99} interceptions={} panel_queries={} wl_motion={} relative={}",
            self.mode, self.interceptions, self.panel_queries, self.delivered, self.delivered
        );
        if matches!(self.mode, Mode::Baseline | Mode::Idle | Mode::Peer) {
            assert_eq!((self.interceptions, self.panel_queries), (0, 0));
        } else {
            assert_eq!(self.interceptions, N * 2);
        }
        assert_eq!(c.physical, Some(Point::new(42., 42.)));
    }
}

fn motion(i: usize) -> InputEvent {
    let delta = Point::new(if i.is_multiple_of(2) { 1. } else { -1. }, 0.);
    InputEvent::PointerMotion {
        delta,
        unaccel: delta,
        time_us: 1_000_000 + i as u64 * 125,
    }
}

fn percentiles(mut ns: Vec<i64>) -> (i64, i64) {
    ns.sort_unstable();
    let at = |p: usize| ns[(ns.len() * p).div_ceil(100) - 1];
    (at(50), at(99))
}

// Probe the same idle hooks in dispatch order, with the ordinary constraint result
// supplied. This includes timer and black_box costs, and excludes the seat itself.
#[expect(
    clippy::disallowed_methods,
    reason = "measure real processing time independently of the synthetic input clock"
)]
fn probe_hooks(run: &mut Run) {
    let state = run.f.state_mut();
    let desktop = state.desktop();
    let mut at = state.pointer_location();
    let mut ns = Vec::with_capacity(N);
    for i in 0..WARMUP + N {
        let event = motion(i);
        let InputEvent::PointerMotion { delta, unaccel, .. } = event else {
            unreachable!()
        };
        let relative = RelativeMotion { delta, unaccel };
        let to = Point::new(at.x() + delta.x(), at.y());
        let mut gated = Gated {
            activate: false,
            relative: Some(relative),
            to: Some(to),
        };
        let t = Instant::now();
        for stage in [control::Stage::Arrival, control::Stage::Dispatch] {
            black_box(control::intercept(
                black_box(&mut *state),
                black_box(&event),
                Origin::Backend,
                stage,
            ));
        }
        pointer::track_motion(
            black_box(&mut *state),
            Origin::Backend,
            at,
            Motion::By(relative),
            &desktop,
            &mut gated,
        );
        black_box(state.pointer_blocked());
        // The old and the new location each get a scene hit.
        black_box(black_box(&*state).agent_pointer_checks());
        black_box(black_box(&*state).agent_pointer_checks());
        let elapsed = t.elapsed().as_nanos() as i64;
        assert_eq!(state.input.control.physical, Some(to));
        if i >= WARMUP {
            ns.push(elapsed);
        }
        at = to;
    }
    let (p50, p99) = percentiles(ns);
    eprintln!(
        "{:?} isolated hooks ns/event p50={p50} p99={p99} target_p99<1000 met={}",
        run.mode,
        p99 < 1000
    );
}

#[test]
#[ignore = "synthetic input timing, run in release mode"]
fn native_input_8khz() {
    use Mode::*;
    eprintln!(
        "8 kHz timestamps, no pacing, {N} samples per mode after {WARMUP} warmup events, debug_assertions={}",
        cfg!(debug_assertions)
    );
    let mut runs: Vec<_> = [Baseline, Idle, Peer, Prompt, Presenting, Active]
        .into_iter()
        .map(Run::new)
        .collect();
    // Alternate order to reduce systematic bias from always running the baseline first.
    for (batch, start) in (0..WARMUP + N).step_by(BATCH).enumerate() {
        for i in 0..runs.len() {
            let index = if batch.is_multiple_of(2) {
                i
            } else {
                runs.len() - 1 - i
            };
            runs[index].batch(start);
        }
    }
    for run in &runs {
        run.report();
    }
    let (baseline, cases) = runs.split_first_mut().unwrap();
    assert_eq!(baseline.mode, Baseline);
    for run in &mut cases[..2] {
        let delta = run
            .samples
            .iter()
            .zip(&baseline.samples)
            .map(|(a, b)| a - b)
            .collect();
        let (p50, p99) = percentiles(delta);
        eprintln!(
            "{:?} paired handle minus baseline ns/event p50={p50} p99={p99} (includes run-to-run noise)",
            run.mode
        );
        probe_hooks(run);
    }
}

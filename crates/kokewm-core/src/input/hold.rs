// SPDX-License-Identifier: GPL-3.0-or-later
//! The input held while the policy decides a binding (m2-plan 3.2): raw events, before
//! Smithay's keyboard sees them, so that xkb's state moves only when they are let go and
//! the modifiers they are delivered with are right.

use std::collections::VecDeque;

use koke_geom::Point;
use smithay::input::keyboard::Keycode;

use super::{InputEvent, KeySource};

/// How many events are held at most.
pub(crate) const HOLD_CAPACITY: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    Backend,
    VirtualPointer,
}

/// Holds input events in order, [`HOLD_CAPACITY`] at most. A pointer motion that follows a
/// held motion of the same kind (a device's, a relative one that does not move the pointer,
/// an absolute one on the same output) joins it instead of taking a place.
#[derive(Debug, Default)]
pub(crate) struct HoldQueue {
    events: VecDeque<(InputEvent, Origin)>,
}

impl HoldQueue {
    /// Holds `ev`. A full queue gives it back: the caller then lets the held events go
    /// (`drain`) and handles `ev` after them.
    #[cfg(test)]
    fn push(&mut self, ev: InputEvent) -> Result<(), InputEvent> {
        self.push_from(ev, Origin::Backend)
    }

    pub(crate) fn push_from(&mut self, ev: InputEvent, origin: Origin) -> Result<(), InputEvent> {
        let last = self
            .events
            .back_mut()
            .filter(|(_, from)| *from == origin)
            .map(|(ev, _)| ev);
        let ev = match (last, ev) {
            (
                Some(InputEvent::PointerMotion {
                    delta,
                    unaccel,
                    time_us,
                }),
                InputEvent::PointerMotion {
                    delta: more,
                    unaccel: more_unaccel,
                    time_us: later,
                },
            )
            | (
                Some(InputEvent::PointerRelative {
                    delta,
                    unaccel,
                    time_us,
                }),
                InputEvent::PointerRelative {
                    delta: more,
                    unaccel: more_unaccel,
                    time_us: later,
                },
            ) => {
                *delta = Point::new(delta.x() + more.x(), delta.y() + more.y());
                *unaccel = Point::new(
                    unaccel.x() + more_unaccel.x(),
                    unaccel.y() + more_unaccel.y(),
                );
                *time_us = later;
                return Ok(());
            }
            (
                Some(last @ InputEvent::PointerMotionAbsolute { .. }),
                ev @ InputEvent::PointerMotionAbsolute { .. },
            ) if same_output(last, &ev) => {
                *last = ev;
                return Ok(());
            }
            (_, ev) => ev,
        };
        if self.events.len() == HOLD_CAPACITY {
            return Err(ev);
        }
        self.events.push_back((ev, origin));
        Ok(())
    }

    /// Lets the held events go, in order.
    pub(crate) fn drain(&mut self) -> impl Iterator<Item = (InputEvent, Origin)> + '_ {
        self.events.drain(..)
    }

    /// Lets the first held event go.
    pub(crate) fn pop(&mut self) -> Option<(InputEvent, Origin)> {
        self.events.pop_front()
    }

    pub(crate) fn pointer_motion_pending(&self) -> bool {
        self.events.iter().any(|(event, _)| {
            matches!(
                event,
                InputEvent::PointerMotion { .. } | InputEvent::PointerMotionAbsolute { .. }
            )
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// The keys of the seat's keyboard down once the held input goes on: `down` (those down
    /// now) with the held presses and releases, in order.
    pub(crate) fn keys_down(&self, down: impl IntoIterator<Item = Keycode>) -> Vec<Keycode> {
        let mut down = Vec::from_iter(down);
        for (event, _) in &self.events {
            match event {
                InputEvent::Key {
                    code,
                    pressed,
                    source: KeySource::Physical,
                    ..
                } => {
                    down.retain(|key| key != code);
                    if *pressed {
                        down.push(*code);
                    }
                }
                InputEvent::KeyboardReset { held } => down.clone_from(held),
                _ => {}
            }
        }
        down
    }
}

/// Whether two absolute motions are on the same output.
fn same_output(a: &InputEvent, b: &InputEvent) -> bool {
    matches!(
        (a, b),
        (
            InputEvent::PointerMotionAbsolute { output: x, .. },
            InputEvent::PointerMotionAbsolute { output: y, .. },
        ) if x == y
    )
}

#[cfg(test)]
mod tests {
    use koke_geom::Point;
    use smithay::input::keyboard::Keycode;

    use super::{HOLD_CAPACITY, HoldQueue};
    use crate::input::{InputEvent, KeySource, OutputId};

    fn key(n: u32, pressed: bool) -> InputEvent {
        InputEvent::Key {
            code: Keycode::new(n),
            pressed,
            time_us: u64::from(n),
            source: KeySource::Physical,
        }
    }

    fn motion(dx: f64, dy: f64, time_us: u64) -> InputEvent {
        InputEvent::PointerMotion {
            delta: Point::new(dx, dy),
            unaccel: Point::new(dx / 2.0, dy / 2.0),
            time_us,
        }
    }

    fn absolute(output: u32, x: f64, time_us: u64) -> InputEvent {
        InputEvent::PointerMotionAbsolute {
            output: OutputId(output),
            at: Point::new(x, 0.0),
            time_us,
        }
    }

    #[test]
    fn keys_and_buttons_are_let_go_in_order() {
        let mut queue = HoldQueue::default();
        let button = InputEvent::PointerButton {
            button: 0x110,
            pressed: true,
            time_us: 5,
        };
        for ev in [key(50, true), button.clone(), key(38, true), key(50, false)] {
            queue.push(ev).expect("room");
        }

        let held: Vec<InputEvent> = queue.drain().map(|(event, _)| event).collect();

        assert_eq!(held, [key(50, true), button, key(38, true), key(50, false)]);
        assert!(queue.is_empty());
    }

    #[test]
    fn pop_lets_the_first_held_event_go() {
        let mut queue = HoldQueue::default();
        queue.push(key(50, true)).expect("room");
        queue.push(key(38, true)).expect("room");

        assert_eq!(queue.pop(), Some((key(50, true), super::Origin::Backend)));
        assert_eq!(queue.pop(), Some((key(38, true), super::Origin::Backend)));
        assert_eq!(queue.pop(), None);
    }

    #[test]
    fn a_virtual_motion_cannot_merge_with_a_physical_one() {
        let mut queue = HoldQueue::default();
        let first = motion(20., 2., 1);
        let second = motion(1., 1., 2);
        queue
            .push_from(first.clone(), super::Origin::VirtualPointer)
            .unwrap();
        queue.push(second.clone()).unwrap();
        assert_eq!(queue.pop(), Some((first, super::Origin::VirtualPointer)));
        assert_eq!(queue.pop(), Some((second, super::Origin::Backend)));
    }

    #[test]
    fn motions_in_a_row_join() {
        let mut queue = HoldQueue::default();
        for ev in [
            motion(1.0, 2.0, 1),
            motion(3.0, -1.0, 2),
            key(38, true),
            motion(1.0, 1.0, 3),
            absolute(0, 10.0, 4),
            absolute(0, 20.0, 5),
            absolute(1, 30.0, 6),
        ] {
            queue.push(ev).expect("room");
        }

        let held: Vec<InputEvent> = queue.drain().map(|(event, _)| event).collect();

        assert_eq!(
            held,
            [
                InputEvent::PointerMotion {
                    delta: Point::new(4.0, 1.0),
                    unaccel: Point::new(2.0, 0.5),
                    time_us: 2,
                },
                key(38, true),
                motion(1.0, 1.0, 3),
                absolute(0, 20.0, 5),
                absolute(1, 30.0, 6),
            ]
        );
    }

    fn relative(dx: f64, dy: f64, time_us: u64) -> InputEvent {
        InputEvent::PointerRelative {
            delta: Point::new(dx, dy),
            unaccel: Point::new(dx * 2.0, dy * 2.0),
            time_us,
        }
    }

    /// D5: the nested host's relative motions join as the device's motions do, but not
    /// with them (each kind moves the pointer its own way).
    #[test]
    fn relative_motions_in_a_row_join() {
        let mut queue = HoldQueue::default();
        for ev in [
            relative(1.0, 2.0, 1),
            relative(3.0, -1.0, 2),
            motion(1.0, 1.0, 3),
            relative(1.0, 1.0, 4),
            key(38, true),
            relative(2.0, 0.0, 5),
        ] {
            queue.push(ev).expect("room");
        }

        let held: Vec<InputEvent> = queue.drain().map(|(event, _)| event).collect();

        assert_eq!(
            held,
            [
                InputEvent::PointerRelative {
                    delta: Point::new(4.0, 1.0),
                    unaccel: Point::new(8.0, 2.0),
                    time_us: 2,
                },
                motion(1.0, 1.0, 3),
                relative(1.0, 1.0, 4),
                key(38, true),
                relative(2.0, 0.0, 5),
            ]
        );
    }

    /// The keys down once the held input goes on: those down now, with the held presses
    /// and releases of the seat's keyboard in order (a virtual keyboard's keys are not its).
    #[test]
    fn the_keys_down_after_the_held_input() {
        let mut queue = HoldQueue::default();
        for ev in [
            key(37, true),
            key(50, false),
            InputEvent::Key {
                code: Keycode::new(64),
                pressed: true,
                time_us: 1,
                source: KeySource::Auxiliary(1),
            },
            key(64, true),
            key(64, false),
            key(133, true),
        ] {
            queue.push(ev).expect("room");
        }

        let mut down = queue.keys_down([Keycode::new(50), Keycode::new(105)]);
        down.sort_by_key(|code| code.raw());

        assert_eq!(
            down,
            [37, 105, 133].map(Keycode::new),
            "50 went up, 64 went down and up"
        );
        assert_eq!(
            HoldQueue::default().keys_down([Keycode::new(50)]),
            [Keycode::new(50)]
        );

        let mut reset = HoldQueue::default();
        reset.push(key(37, true)).expect("room");
        reset
            .push(InputEvent::KeyboardReset {
                held: vec![Keycode::new(64)],
            })
            .expect("room");
        assert_eq!(
            reset.keys_down([Keycode::new(50)]),
            [Keycode::new(64)],
            "a reset leaves its keys"
        );
    }

    #[test]
    fn a_full_queue_gives_the_event_back_but_motions_still_join() {
        let mut queue = HoldQueue::default();
        for n in 0..HOLD_CAPACITY as u32 - 1 {
            queue.push(key(n, true)).expect("room");
        }
        queue.push(motion(1.0, 0.0, 1)).expect("the last place");
        queue
            .push(motion(1.0, 0.0, 2))
            .expect("joins the last motion");

        assert_eq!(queue.push(key(99, true)), Err(key(99, true)));
        assert_eq!(queue.drain().count(), HOLD_CAPACITY);
    }
}

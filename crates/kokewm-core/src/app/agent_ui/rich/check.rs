// SPDX-License-Identifier: GPL-3.0-or-later
//! What the cards must have whatever the template says: else none of them is shown and the
//! bitmap controls ask.

use super::Surface;
use crate::app::agent::{Decision, Panel, Scope};
use crate::app::agent_ui::Area;
use crate::app::agent_ui::rows::{forced, rows};
use crate::app::agent_ui::template::Data;

/// Between two sums of the same lengths.
const ROUNDING: f64 = 0.01;

/// Whether the cards say what is asked for and answer it, and each grant can be ended.
/// `read` is what the prompt shows whole.
pub(super) fn cards(surface: &Surface, panel: &Panel, read: &[Data]) -> Result<(), &'static str> {
    let count = |decision| {
        let decisions = surface.decisions.values();
        decisions.filter(|(d, _)| *d == decision).count()
    };
    let asked = usize::from(panel.pending.is_some());
    if [Decision::Deny, Decision::Allow].map(count) != [asked; 2] {
        return Err("not one Deny and one Allow for a request");
    }
    if let Some(request) = &panel.pending {
        let window: &[_] = match request.scope {
            Scope::Window(_) => &[Data::AppName, Data::Identity],
            Scope::Desktop => &[],
        };
        let mut needed = window.iter().chain(&[Data::Requester]);
        if !needed.all(|data| read.contains(data)) {
            return Err("a request without all of who asks for what");
        }
    }
    let entries: Vec<_> = rows(panel).collect();
    let many = entries.len() > 1;
    let expanded = panel.expanded || forced(panel);
    let mut expected = 2 * asked;
    if !entries.is_empty() && !forced(panel) {
        expected += 1;
        if count(Decision::ToggleList) != 1 {
            return Err("missing list toggle");
        }
    }
    if many {
        expected += 1;
        if count(Decision::TakeAll) != 1 {
            return Err("missing global take-back");
        }
    }
    if !many || expanded {
        for row in entries {
            expected += 1;
            if count(Decision::Take(row.grant.id)) != 1 {
                return Err("not one way to end each row");
            }
            if panel
                .closing
                .get(&row.grant.id)
                .is_some_and(|c| c.extendable)
            {
                expected += 1;
                if count(Decision::Extend(row.grant.id)) != 1 {
                    return Err("missing extension");
                }
            }
        }
    }
    if expected != surface.decisions.len() {
        return Err("unexpected controls");
    }
    places(surface)
}

/// Whether a badge ends `grant` and does nothing else.
pub(super) fn badge(surface: &Surface, grant: u64) -> Result<(), &'static str> {
    let mut decisions = surface.decisions.values().map(|(decision, _)| *decision);
    if decisions.next() != Some(Decision::Take(grant)) || decisions.next().is_some() {
        return Err("a badge that does not end its grant");
    }
    places(surface)
}

/// Whether each button is whole on a card, where it takes the pointer, and none over another.
fn places(surface: &Surface) -> Result<(), &'static str> {
    let buttons: Vec<Area> = surface.decisions.values().map(|(_, area)| *area).collect();
    let on_card = |b: &Area| {
        surface.cards.iter().any(|card| {
            b.left() >= card.left() - ROUNDING
                && b.top() >= card.top() - ROUNDING
                && b.right() <= card.right() + ROUNDING
                && b.bottom() <= card.bottom() + ROUNDING
        })
    };
    if !(buttons.iter()).all(|b| b.width() > 0. && b.height() > 0. && on_card(b)) {
        return Err("a button that is not on a card");
    }
    let mut pairs = (buttons.iter().enumerate())
        .flat_map(|(i, a)| buttons[i + 1..].iter().map(move |b| (a, b)));
    if pairs.any(|(a, b)| a.intersects(b)) {
        return Err("a button over another");
    }
    Ok(())
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! What the word with which kokeWM says why a grant ended means to its holder.

/// `reason` as kokeWM tells it, with what it means if that is known.
pub(crate) fn describe(reason: &str) -> String {
    let meaning = match reason {
        "denied" => "the user denied it",
        "taken_back" => "the user took it back",
        "returned" => "it was returned",
        "away" => "the user was away",
        "unused" => "the grant was unused",
        "expired" => "its time was up",
        "unanswered" => "nobody answered the request in time",
        "replaced" => "the user allowed another request instead",
        "prompt_outdated" => "the prompt changed before it was answered",
        "target_unavailable" => "the target is gone or cannot be delegated",
        "seat_unavailable" => "its seat was no longer available when the user allowed it",
        "seat_unsupported" => {
            "the application takes no separate seat, and its input could not go through the user's"
        }
        "display_unavailable" => "it could not be shown to the user",
        _ => return reason.into(),
    };
    format!("{reason} ({meaning})")
}

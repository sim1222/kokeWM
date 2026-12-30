// SPDX-License-Identifier: GPL-3.0-or-later
namespace Koke.Agent;

/// <summary>Why a grant, or the request for one, ended.</summary>
public enum GrantEndReason
{
    /// <summary>A reason this SDK does not know: see <see cref="EndedGrant.ServerReason"/>.</summary>
    Unknown,

    /// <summary>The user denied the request. Do not simply ask again.</summary>
    Denied,

    /// <summary>The user took it back. Do not simply ask again.</summary>
    TakenBack,

    /// <summary>The agent returned it, or withdrew the request.</summary>
    Returned,

    /// <summary>Its time was up.</summary>
    Expired,

    /// <summary>Nobody answered the request in time.</summary>
    Unanswered,

    /// <summary>The user allowed another request, which ended this grant.</summary>
    Replaced,

    /// <summary>What the user was asked had changed before the answer.</summary>
    PromptOutdated,

    /// <summary>The target is gone, or cannot be delegated anymore.</summary>
    TargetUnavailable,

    /// <summary>The seat was no longer to be had when the user allowed the request.</summary>
    SeatUnavailable,

    /// <summary>The app takes no separate seat, and input could not go through the user's instead.</summary>
    SeatUnsupported,

    /// <summary>The grant could not be shown to the user.</summary>
    DisplayUnavailable,

    /// <summary>The agent stopped using the target.</summary>
    Unused,

    /// <summary>The user was away.</summary>
    Away,
}

/// <summary>A grant or request of this connection that is over.</summary>
/// <param name="Number">Its public number.</param>
/// <param name="Reason">Why it ended.</param>
/// <param name="ServerReason">The reason as kokeWM sent it.</param>
public sealed record EndedGrant(ulong Number, GrantEndReason Reason, string ServerReason)
{
    internal static EndedGrant Of(Wire.Ended ended) => new(
        ended.Grant,
        ended.Reason switch
        {
            "denied" => GrantEndReason.Denied,
            "taken_back" => GrantEndReason.TakenBack,
            "returned" => GrantEndReason.Returned,
            "unused" => GrantEndReason.Unused,
            "away" => GrantEndReason.Away,
            "expired" => GrantEndReason.Expired,
            "unanswered" => GrantEndReason.Unanswered,
            "replaced" => GrantEndReason.Replaced,
            "prompt_outdated" => GrantEndReason.PromptOutdated,
            "target_unavailable" => GrantEndReason.TargetUnavailable,
            "seat_unavailable" => GrantEndReason.SeatUnavailable,
            "seat_unsupported" => GrantEndReason.SeatUnsupported,
            "display_unavailable" => GrantEndReason.DisplayUnavailable,
            _ => GrantEndReason.Unknown,
        },
        ended.Reason);
}

// SPDX-License-Identifier: GPL-3.0-or-later
namespace Koke.Agent;

/// <summary>What a grant allows.</summary>
public enum AgentAccess
{
    /// <summary>To see the target.</summary>
    Screen,

    /// <summary>To send input to the target.</summary>
    Input,
}

/// <summary>Where a grant stands.</summary>
public enum GrantState
{
    /// <summary>A state this SDK does not know. It allows nothing.</summary>
    Unknown,

    /// <summary>Behind other requests; the user is not asked yet.</summary>
    Queued,

    /// <summary>The user is asked.</summary>
    Pending,

    /// <summary>Allowed, and not yet shown on every monitor or ready for input.</summary>
    Presenting,

    /// <summary>Usable.</summary>
    Active,
}

/// <summary>The devices input arrives from.</summary>
public enum SeatMode
{
    /// <summary>A keyboard and a pointer apart from the user's, with which both can work in the same
    /// app at once. Many apps take no second seat; control of a window then falls back to
    /// <see cref="Existing"/>.</summary>
    Separate,

    /// <summary>The user's seat, which every app knows. The default. Input is refused as
    /// <see cref="AgentErrorCode.Busy"/> while the user works in a window of the same app.</summary>
    Existing,
}

/// <summary>What would end a grant first without further activity.</summary>
public enum GrantDeadline
{
    /// <summary>A condition this SDK does not know.</summary>
    Unknown,

    /// <summary>The agent has not used the target.</summary>
    Unused,

    /// <summary>The user has not provided physical input.</summary>
    Away,

    /// <summary>The time limit, which the user can extend.</summary>
    Limit,
}

/// <summary>A grant of this connection.</summary>
/// <param name="Number">Its public number, as the panel shows it.</param>
/// <param name="Access">What it allows.</param>
/// <param name="State">Where it stands.</param>
/// <param name="Target">What it covers.</param>
/// <param name="Seat">The devices, for input: those asked for, and once it is active those in use.</param>
/// <param name="ExpiresIn">Time left at this snapshot without further activity or extension.</param>
public sealed record GrantInfo(
    ulong Number, AgentAccess Access, GrantState State, AgentTarget Target, SeatMode? Seat, TimeSpan? ExpiresIn)
{
    /// <summary>Whether input goes through the user's seat since the window could not have the
    /// separate one that was asked for.</summary>
    public bool SeatFallback { get; init; }

    /// <summary>The earliest deadline, or null before activation or on older servers.</summary>
    public GrantDeadline? EndsBy { get; init; }

    internal static GrantInfo Of(Wire.Grant grant) => new(
        grant.Number,
        grant.Access switch
        {
            "screen" => AgentAccess.Screen,
            "input" => AgentAccess.Input,
            _ => throw AgentException.Protocol($"a grant has the unknown access '{grant.Access}'"),
        },
        grant.State switch
        {
            "queued" => GrantState.Queued,
            "pending" => GrantState.Pending,
            "presenting" => GrantState.Presenting,
            "active" => GrantState.Active,
            _ => GrantState.Unknown,
        },
        grant.Target.ToPublic(),
        grant.SeatMode,
        grant.ExpiresMs is { } ms ? TimeSpan.FromMilliseconds(ms) : null)
    {
        SeatFallback = grant.SeatFallback,
        EndsBy = grant.EndsBy switch
        {
            null => null,
            "unused" => GrantDeadline.Unused,
            "away" => GrantDeadline.Away,
            "limit" => GrantDeadline.Limit,
            _ => GrantDeadline.Unknown,
        },
    };
}

/// <summary>The grants of this connection at one moment.</summary>
/// <param name="Revision">Grows with every change of them.</param>
/// <param name="Grants">Those that have not ended.</param>
public sealed record AgentStatus(ulong Revision, IReadOnlyList<GrantInfo> Grants)
{
    /// <summary>The last ones that ended, and why. Empty if this kokeWM does not tell.</summary>
    public IReadOnlyList<EndedGrant> Ended { get; init; } = [];
}

/// <summary>Why a wait returned.</summary>
public enum WaitReason
{
    /// <summary>Something changed.</summary>
    Changed,

    /// <summary>Nothing changed for as long as asked.</summary>
    Quiet,

    /// <summary>The time was up first.</summary>
    Timeout,

    /// <summary>The grant ended: <see cref="AgentStatus.Ended"/> tells why.</summary>
    Ended,
}

/// <summary>The end of a wait.</summary>
/// <param name="Reason">Why it returned.</param>
/// <param name="Revision">The revision to wait from next, if told.</param>
public sealed record WaitResult(WaitReason Reason, ulong? Revision);

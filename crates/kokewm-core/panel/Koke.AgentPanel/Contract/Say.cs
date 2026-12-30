// SPDX-License-Identifier: GPL-3.0-or-later
using Koke.Policy.Sdk;

namespace Koke.AgentPanel;

/// <summary>A text.</summary>
public abstract record Say
{
    private Say()
    {
    }

    /// <summary>
    /// Ours, in Japanese and in English; the English, all ASCII, is also what the built-in
    /// font shows. {Joint}, {Controls} and {Views} count distinct rows, {Peer} is the
    /// agent's and {Pid} its process's. An empty text takes its room.
    /// </summary>
    public sealed record Words(string Ja, string En) : Say;

    /// <summary>What someone else chose, which kokeWM makes safe to show.</summary>
    public sealed record Of(Data Data) : Say;

    /// <summary>Its parts that are not empty with a middle dot between them, or a hyphen in the built-in font.</summary>
    public sealed record Join(params UiList<Say> Parts) : Say;

    /// <summary>A text of the protocol's, in Japanese if <paramref name="Table"/> has it and as it is if not.</summary>
    public sealed record Known(Data Data, UiList<AgentPanel.Known> Table) : Say;
}

/// <summary>A text of the protocol's and what it is in Japanese.</summary>
public sealed record Known(string En, string Ja);

/// <summary>The texts kokeWM gives. Inside <see cref="Each"/> they are that grant's.</summary>
public enum Data
{
    /// <summary>The app's own name for itself.</summary>
    AppName,
    /// <summary>All that tells which window it is.</summary>
    Identity,
    /// <summary>The window's number; empty for the desktop.</summary>
    WindowNumber,
    /// <summary>The agent and how it is connected.</summary>
    Requester,
    /// <summary>What the agent calls itself, which nobody checks; empty without a name.</summary>
    AgentName,
    /// <summary>Whose pointer and keyboard it has; empty for viewing.</summary>
    Seat,
    /// <summary>What just happened.</summary>
    Notice,
}

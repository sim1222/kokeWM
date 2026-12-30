// SPDX-License-Identifier: GPL-3.0-or-later
using Koke.Policy.Sdk;

namespace Koke.AgentPanel;

/// <summary>What kokeWM tells about what is shown. Inside <see cref="Each"/> it is about that grant.</summary>
public enum Fact
{
    /// <summary>It is about control, not viewing.</summary>
    Controls,
    /// <summary>It is about the whole desktop, not a window.</summary>
    Desktop,
    /// <summary>The agent has a pointer and a keyboard of its own.</summary>
    SeparateSeat,
    /// <summary>Allowing the request ends a grant.</summary>
    Conflict,
    /// <summary>The same agent has the other access (viewing for control) to all the request is about.</summary>
    OtherWhole,
    /// <summary>The same agent has the other access to a part of the desktop asked for.</summary>
    OtherPart,
    /// <summary>Allowing the request ends this grant.</summary>
    Ends,
    /// <summary>More than one grant is in effect.</summary>
    Many,
    /// <summary>A row combines viewing and control.</summary>
    AnyJoint,
    /// <summary>A row grants control alone.</summary>
    AnyControls,
    /// <summary>A row grants viewing alone.</summary>
    AnyViews,
    /// <summary>
    /// The surface is narrower than <see cref="PanelDefinition.MaxWidth"/>, or a badge with a
    /// name than <see cref="PanelDefinition.NamedBadgeWidth"/>.
    /// </summary>
    Narrow,
    /// <summary>The texts are in Japanese.</summary>
    Japanese,
    /// <summary>The agent gave itself a name.</summary>
    Named,
    /// <summary>Viewing and control were requested together.</summary>
    Joint,
    /// <summary>User inactivity can end access.</summary>
    HasAway,
    /// <summary>Access has a renewable time limit.</summary>
    HasLimit,
    /// <summary>The list is open.</summary>
    Expanded,
    /// <summary>A request or a warning keeps the list open.</summary>
    Forced,
    /// <summary>Only control will end.</summary>
    EndsControl,
    /// <summary>Only viewing will end.</summary>
    EndsViewing,
    /// <summary>The agent has not used access.</summary>
    Unused,
    /// <summary>The user has not provided input.</summary>
    Away,
    /// <summary>The time limit is the reason.</summary>
    Limit,
    /// <summary>The time limit can be renewed now.</summary>
    Extendable,
}

/// <summary>That <paramref name="Fact"/> is so, or is not.</summary>
public readonly record struct Term(Fact Fact, bool Holds);

/// <summary>Holds when each of <paramref name="Terms"/> does. <see cref="Given"/> has each fact.</summary>
public sealed record When(UiList<Term> Terms)
{
    /// <summary>Holds whatever the facts are.</summary>
    public static When Always { get; } = new([]);

    /// <summary>Both hold.</summary>
    public static When operator &(When a, When b) => new([.. a.Terms, .. b.Terms]);

    /// <summary>The one fact of <paramref name="when"/> the other way around.</summary>
    /// <exception cref="InvalidOperationException">It has not exactly one fact.</exception>
    public static When operator !(When when) => when.Terms is [var term]
        ? new([term with { Holds = !term.Holds }])
        : throw new InvalidOperationException("only a single fact is negated");

    /// <summary>Whether it holds while <paramref name="facts"/>, and no others, are so.</summary>
    public bool Holds(IReadOnlyCollection<Fact> facts) => Terms.All(t => facts.Contains(t.Fact) == t.Holds);
}

/// <summary>Each fact as a condition.</summary>
public static class Given
{
    /// <inheritdoc cref="Fact.Controls"/>
    public static When Controls { get; } = Of(Fact.Controls);

    /// <inheritdoc cref="Fact.Desktop"/>
    public static When Desktop { get; } = Of(Fact.Desktop);

    /// <inheritdoc cref="Fact.SeparateSeat"/>
    public static When SeparateSeat { get; } = Of(Fact.SeparateSeat);

    /// <inheritdoc cref="Fact.Conflict"/>
    public static When Conflict { get; } = Of(Fact.Conflict);

    /// <inheritdoc cref="Fact.OtherWhole"/>
    public static When OtherWhole { get; } = Of(Fact.OtherWhole);

    /// <inheritdoc cref="Fact.OtherPart"/>
    public static When OtherPart { get; } = Of(Fact.OtherPart);

    /// <inheritdoc cref="Fact.Ends"/>
    public static When Ends { get; } = Of(Fact.Ends);

    /// <inheritdoc cref="Fact.Many"/>
    public static When Many { get; } = Of(Fact.Many);

    /// <inheritdoc cref="Fact.AnyJoint"/>
    public static When AnyJoint { get; } = Of(Fact.AnyJoint);

    /// <inheritdoc cref="Fact.AnyControls"/>
    public static When AnyControls { get; } = Of(Fact.AnyControls);

    /// <inheritdoc cref="Fact.AnyViews"/>
    public static When AnyViews { get; } = Of(Fact.AnyViews);

    /// <inheritdoc cref="Fact.Narrow"/>
    public static When Narrow { get; } = Of(Fact.Narrow);

    /// <inheritdoc cref="Fact.Japanese"/>
    public static When Japanese { get; } = Of(Fact.Japanese);

    /// <inheritdoc cref="Fact.Named"/>
    public static When Named { get; } = Of(Fact.Named);

    /// <inheritdoc cref="Fact.Joint"/>
    public static When Joint { get; } = Of(Fact.Joint);

    /// <inheritdoc cref="Fact.HasAway"/>
    public static When HasAway { get; } = Of(Fact.HasAway);

    /// <inheritdoc cref="Fact.HasLimit"/>
    public static When HasLimit { get; } = Of(Fact.HasLimit);

    /// <inheritdoc cref="Fact.Expanded"/>
    public static When Expanded { get; } = Of(Fact.Expanded);

    /// <inheritdoc cref="Fact.Forced"/>
    public static When Forced { get; } = Of(Fact.Forced);

    /// <inheritdoc cref="Fact.EndsControl"/>
    public static When EndsControl { get; } = Of(Fact.EndsControl);

    /// <inheritdoc cref="Fact.EndsViewing"/>
    public static When EndsViewing { get; } = Of(Fact.EndsViewing);

    /// <inheritdoc cref="Fact.Unused"/>
    public static When Unused { get; } = Of(Fact.Unused);

    /// <inheritdoc cref="Fact.Away"/>
    public static When Away { get; } = Of(Fact.Away);

    /// <inheritdoc cref="Fact.Limit"/>
    public static When Limit { get; } = Of(Fact.Limit);

    /// <inheritdoc cref="Fact.Extendable"/>
    public static When Extendable { get; } = Of(Fact.Extendable);

    private static When Of(Fact fact) => new([new Term(fact, true)]);
}

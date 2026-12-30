// SPDX-License-Identifier: GPL-3.0-or-later
using Koke.Policy.Sdk;

namespace Koke.AgentPanel;

/// <summary>
/// A piece of the controls, declared once and expanded by kokeWM for what it shows. Nothing
/// gives way to anything else in a layout: what has no room is not shown at all.
/// </summary>
public abstract record Part
{
    private protected Part()
    {
    }
}

/// <summary>A box around <paramref name="Children"/>.</summary>
public sealed record Box(params UiList<Part> Children) : Part
{
    /// <summary>
    /// Its layout and shape. Only the direction, the alignments, the gap, the padding, the
    /// corner radius, the border's width and the shadows are taken.
    /// </summary>
    public required UiStyle Style { get; init; }

    /// <summary>Its width; null: its contents'.</summary>
    public Extent? Width { get; init; }

    /// <summary>Its height; null: its contents'.</summary>
    public float? Height { get; init; }

    /// <summary>What it is filled with.</summary>
    public Tone? Fill { get; init; }

    /// <summary>Its border's color.</summary>
    public Tone? Edge { get; init; }

    /// <summary>It is repainted apart from the rest.</summary>
    public bool Layer { get; init; }

    /// <summary>It takes the pointer from what is under it, and has to fit the output whole.</summary>
    public bool Card { get; init; }
}

/// <summary>One line of text, <paramref name="Width"/> wide whatever the fonts are.</summary>
public sealed record Label(Say Text, Type Type, Extent Width) : Part
{
    /// <summary>The text's color.</summary>
    public required Tone Ink { get; init; }

    /// <summary>Where in its width the text is.</summary>
    public UiTextAlign Align { get; init; } = UiTextAlign.Start;

    /// <summary>What happens to a text without room.</summary>
    public Fit Fit { get; init; } = Fit.Whole;

    /// <summary>As many lines as the text needs, each a child of the box around the label.</summary>
    public bool Wrap { get; init; }

    /// <summary>The room the text may take, if not its width: it then reaches out of the label.</summary>
    public float? Room { get; init; }
}

/// <summary>A glyph alone, <paramref name="Side"/> wide and high.</summary>
public sealed record Picture(Glyph Glyph, float Side, Tone Ink) : Part;

/// <summary>The part of the time that is left, as a bar with round ends. It is a layer.</summary>
public sealed record Meter(Extent Width, float Height, Tone Fill, Tone Track) : Part;

/// <summary>
/// The time left in captions, a figure in each cell of <paramref name="Cell"/>. The cells are
/// children of the box around it.
/// </summary>
public sealed record Figures(Clock Clock, float Cell, float Colon, Tone Ink) : Part;

/// <summary>
/// A button, with its text in its middle. It is a layer. kokeWM alone knows what
/// <paramref name="Act"/> does and to which grant, and which look the button has now.
/// </summary>
public sealed record Button(Act Act, Say Text, Extent Width, float Height) : Part
{
    /// <summary>Between the text's slot and each end of the button.</summary>
    public const float TextInset = 6;

    /// <summary>Its corners.</summary>
    public required float CornerRadius { get; init; }

    /// <summary>Without the pointer.</summary>
    public required Look Rest { get; init; }

    /// <summary>Under the pointer.</summary>
    public required Look Hover { get; init; }

    /// <summary>Held down.</summary>
    public required Look Pressed { get; init; }

    /// <summary>While it takes no click yet.</summary>
    public required Look Asleep { get; init; }
}

/// <summary>
/// The children of the first of <paramref name="Cases"/> that holds, or nothing. They are
/// children of the box around it.
/// </summary>
public sealed record Choose(params UiList<Case> Cases) : Part;

/// <summary>What is shown <paramref name="When"/>.</summary>
public sealed record Case(When When, params UiList<Part> Children);

/// <summary>
/// <paramref name="Child"/> for each grant in effect, with that grant's facts, data, time and
/// accent. They are children of the box around it.
/// </summary>
public sealed record Each(Part Child) : Part;

/// <summary>A button's colors in one state.</summary>
public sealed record Look(Tone Fill, Tone Edge, Tone Ink);

/// <summary>What a text does without room.</summary>
public enum Fit
{
    /// <summary>It has to have it, or none of this is shown.</summary>
    Whole,
    /// <summary>It is cut.</summary>
    Ellipsis,
}

/// <summary>The glyphs kokeWM draws.</summary>
public enum Glyph
{
    /// <summary>Viewing.</summary>
    Eye,
    /// <summary>Control.</summary>
    Pointer,
    /// <summary>The desktop.</summary>
    Display,
    /// <summary>A window.</summary>
    Window,
}

/// <summary>What a button asks for.</summary>
public enum Act
{
    /// <summary>Refuses the request.</summary>
    Deny,
    /// <summary>Allows the request.</summary>
    Allow,
    /// <summary>Ends this grant.</summary>
    Take,
    /// <summary>Ends every grant.</summary>
    TakeAll,
    /// <summary>Renews the time limit of this row.</summary>
    Extend,
    /// <summary>Opens or closes the list.</summary>
    ToggleList,
}

/// <summary>How the time left is written.</summary>
public enum Clock
{
    /// <summary>Two figures of seconds.</summary>
    Seconds,
    /// <summary>Minutes, a colon and seconds.</summary>
    Minutes,
}
